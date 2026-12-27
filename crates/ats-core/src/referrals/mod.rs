//! Referral links (career-site-and-fast-apply spec §§5.8, 7.7, 7.10): one user's link to one
//! job, the code that attributes a submission to it, and the user's own list with the count of
//! the applications it brought. A referrer never reads those applications.

use std::collections::HashMap;

use argon2::password_hash::rand_core::{OsRng, RngCore};
use jiff::Timestamp;
use sqlx::Row;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{BusinessUnitId, JobId, ReferralLinkId, UserId};
use crate::jobs::JobStatus;
use crate::jobs::drafts::ListCursor;
use crate::repo::{business_units, from_micros, jobs, micros, record_query, tenant_sql};
use crate::tenancy::TenantTx;

const CODE_LENGTH: usize = 22;
const BASE_62: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

const INSERT: &str = "INSERT INTO referral_links
    (id, organization_id, business_unit_id, job_id, referrer_user_id, code, created_at)
VALUES ($2, $1, $3, $4, $5, $6, to_timestamp($7::float8 / 1000000))
ON CONFLICT (organization_id, job_id, referrer_user_id) DO NOTHING";

const OWN: &str =
    "SELECT id, code, (extract(epoch FROM created_at) * 1000000)::bigint AS created_at
FROM referral_links
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
  AND referrer_user_id = $4";

const LIST: &str = "SELECT l.id, l.job_id, j.title, j.status, l.code,
    (extract(epoch FROM l.created_at) * 1000000)::bigint AS created_at,
    (SELECT count(*) FROM applications a
      WHERE a.organization_id = l.organization_id AND a.business_unit_id = l.business_unit_id
        AND a.referral_link_id = l.id) AS applications
FROM referral_links l
JOIN jobs j ON j.organization_id = l.organization_id AND j.business_unit_id = l.business_unit_id
  AND j.id = l.job_id
WHERE /*tenant*/l.organization_id = $1 AND l.business_unit_id = $2 AND l.referrer_user_id = $3
  AND ($4::bigint IS NULL
       OR (l.created_at, l.id) < (to_timestamp($4::float8 / 1000000), $5::uuid))
ORDER BY l.created_at DESC, l.id DESC
LIMIT $6";

const RESOLVE: &str = "SELECT l.id
FROM referral_links l
JOIN users u ON u.organization_id = l.organization_id AND u.id = l.referrer_user_id
WHERE /*tenant*/l.organization_id = $1 AND l.business_unit_id = $2 AND l.job_id = $3
  AND l.code = $4 AND u.status = 'active'";

const REFERRERS: &str = "SELECT a.id AS application_id, u.id, u.display_name
FROM applications a
JOIN referral_links l ON l.organization_id = a.organization_id AND l.id = a.referral_link_id
JOIN users u ON u.organization_id = l.organization_id AND u.id = l.referrer_user_id
WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.id = ANY($3)";

const SLUG: &str = "SELECT slug FROM organizations WHERE id = $1";

/// The queries of this module, for the REL-01 test.
pub const QUERIES: [&str; 5] = [INSERT, OWN, LIST, RESOLVE, REFERRERS];

/// A row of `referral_links`: one user's link to one job.
///
/// The code attributes an application to the referrer, so the type has no `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct ReferralLink {
    pub id: ReferralLinkId,
    pub business_unit_id: BusinessUnitId,
    pub job_id: JobId,
    pub referrer_user_id: UserId,
    /// 22 random base-62 characters.
    pub code: String,
    pub created_at: Timestamp,
}

#[derive(Debug, thiserror::Error)]
pub enum CreateError {
    #[error("the job was not found")]
    NotFound,
    #[error("the job is not open")]
    JobState(JobStatus),
    #[error("the job's business unit is archived")]
    UnitArchived,
    #[error(transparent)]
    Db(#[from] DbError),
}

/// The caller's link to a job.
#[derive(Clone)]
pub struct Created {
    pub id: ReferralLinkId,
    pub code: String,
    pub created_at: Timestamp,
    /// `false` when the caller already had the link.
    pub created: bool,
}

/// One of a user's own links.
#[derive(Clone)]
pub struct OwnLink {
    pub id: ReferralLinkId,
    pub job_id: JobId,
    pub job_title: String,
    pub job_status: JobStatus,
    pub code: String,
    pub created_at: Timestamp,
    /// The applications attributed to the link.
    pub applications: u64,
}

pub struct OwnLinks {
    /// Newest first.
    pub items: Vec<OwnLink>,
    pub next_cursor: Option<ListCursor>,
}

/// The user a referred application names to staff.
pub struct Referrer {
    pub id: UserId,
    pub display_name: String,
}

/// `CODE_LENGTH` characters, each uniform over base 62: a byte past the last whole multiple of
/// 62 is drawn again.
fn new_code() -> String {
    let mut code = String::with_capacity(CODE_LENGTH);
    let mut bytes = [0; CODE_LENGTH];
    while code.len() < CODE_LENGTH {
        OsRng.fill_bytes(&mut bytes);
        let wanted = CODE_LENGTH - code.len();
        code.extend(
            bytes
                .iter()
                .filter(|byte| **byte < 248)
                .take(wanted)
                .map(|byte| char::from(BASE_62[usize::from(byte % 62)])),
        );
    }
    code
}

fn has_code_form(code: &str) -> bool {
    code.len() == CODE_LENGTH && code.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// The link of `referrer` to the open job `job` of a unit that is not archived, made now when
/// there is none. Concurrent calls make one link.
pub async fn create(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    referrer: UserId,
    now: Timestamp,
) -> Result<Created, CreateError> {
    let found = jobs::get_for_share(tx, unit, job)
        .await?
        .ok_or(CreateError::NotFound)?;
    if found.status != JobStatus::Open {
        return Err(CreateError::JobState(found.status));
    }
    if business_units::is_archived(tx, unit).await? {
        return Err(CreateError::UnitArchived);
    }
    let organization = tx.organization_id().as_uuid();
    record_query(INSERT);
    let inserted = sqlx::query(INSERT)
        .bind(organization)
        .bind(ReferralLinkId::new().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(referrer.as_uuid())
        .bind(new_code())
        .bind(micros(now))
        .execute(tx.conn())
        .await
        .map_err(DbError::from)?;
    let row = sqlx::query(&tenant_sql(OWN))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(referrer.as_uuid())
        .fetch_one(tx.conn())
        .await
        .map_err(DbError::from)?;
    let read = || -> Result<Created, sqlx::Error> {
        Ok(Created {
            id: ReferralLinkId::from_uuid(row.try_get("id")?),
            code: row.try_get("code")?,
            created_at: from_micros(row.try_get("created_at")?),
            created: inserted.rows_affected() == 1,
        })
    };
    Ok(read().map_err(DbError::from)?)
}

/// One page of the links `referrer` owns in `unit`.
pub async fn list(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    referrer: UserId,
    after: Option<ListCursor>,
    limit: u32,
) -> Result<OwnLinks, DbError> {
    let rows = sqlx::query(&tenant_sql(LIST))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(referrer.as_uuid())
        .bind(after.map(|cursor| micros(cursor.created_at)))
        .bind(after.map(|cursor| cursor.id.as_uuid()))
        // One more than the page, to know whether another page follows.
        .bind(i64::from(limit) + 1)
        .fetch_all(tx.conn())
        .await?;
    let mut items = rows
        .iter()
        .map(|row| {
            let status: String = row.try_get("status")?;
            Ok(OwnLink {
                id: ReferralLinkId::from_uuid(row.try_get("id")?),
                job_id: JobId::from_uuid(row.try_get("job_id")?),
                job_title: row.try_get("title")?,
                job_status: JobStatus::parse(&status)
                    .ok_or_else(|| DbError::Query("a job holds an unknown status".into()))?,
                code: row.try_get("code")?,
                created_at: from_micros(row.try_get("created_at")?),
                applications: u64::try_from(row.try_get::<i64, _>("applications")?)
                    .map_err(|_| DbError::Query("a negative count".into()))?,
            })
        })
        .collect::<Result<Vec<_>, DbError>>()?;
    let more = items.len() > limit as usize;
    items.truncate(limit as usize);
    // The cursor of the job lists, over the link's position.
    let next_cursor = items.last().filter(|_| more).map(|last| ListCursor {
        created_at: last.created_at,
        id: JobId::from_uuid(last.id.as_uuid()),
    });
    Ok(OwnLinks { items, next_cursor })
}

/// The link `code` names, when it is a link to this job whose referrer is active.
pub(crate) async fn resolve(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    code: &str,
) -> Result<Option<ReferralLinkId>, DbError> {
    if !has_code_form(code) {
        return Ok(None);
    }
    let found: Option<Uuid> = sqlx::query_scalar(&tenant_sql(RESOLVE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(code)
        .fetch_optional(tx.conn())
        .await?;
    Ok(found.map(ReferralLinkId::from_uuid))
}

/// Who referred each of `applications` that was referred, for staff who read them.
pub(crate) async fn referrers(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    applications: &[Uuid],
) -> Result<HashMap<Uuid, Referrer>, DbError> {
    let rows = sqlx::query(&tenant_sql(REFERRERS))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(applications)
        .fetch_all(tx.conn())
        .await?;
    rows.iter()
        .map(|row| {
            Ok((
                row.try_get("application_id")?,
                Referrer {
                    id: UserId::from_uuid(row.try_get("id")?),
                    display_name: row.try_get("display_name")?,
                },
            ))
        })
        .collect()
}

/// The slug of the transaction's organization, which its public job pages are under.
pub async fn organization_slug(tx: &mut TenantTx) -> Result<String, DbError> {
    Ok(sqlx::query_scalar(SLUG)
        .bind(tx.organization_id().as_uuid())
        .fetch_one(tx.conn())
        .await?)
}

#[cfg(test)]
mod tests {
    use crate::auth::OrgRole;
    use crate::db;
    use crate::testing::{self, TestDatabase, pipeline::insert_application};

    use super::*;

    /// REL-01: with row-level security open, only the explicit filters keep another
    /// organization's and another unit's rows out.
    #[tokio::test]
    async fn every_referral_query_filters_on_the_organization_and_the_unit() {
        let database = TestDatabase::create().await;
        let pool = db::connect(&database.settings()).await.unwrap();
        db::migrate(&pool).await.unwrap();
        let (org, first) = testing::create_organization(&pool, "org-a").await;
        let second = testing::create_business_unit(&pool, org, "second").await;
        let (other, other_unit) = testing::create_organization(&pool, "org-b").await;
        let referrer =
            testing::insert_user(&pool, org, "referrer@example.test", OrgRole::Member, None).await;
        let now: Timestamp = "2026-01-01T09:00:00Z".parse().unwrap();
        let mut applications = Vec::new();
        for (unit, email) in [(first, "one@example.test"), (second, "two@example.test")] {
            let candidate = testing::insert_candidate(
                &pool,
                org,
                unit,
                referrer,
                "Example Candidate",
                email,
                now,
            )
            .await;
            applications.push(insert_application(&pool, org, unit, candidate, referrer, now).await);
        }
        let jobs: Vec<JobId> = applications
            .iter()
            .map(|a| JobId::from_uuid(a.job_id))
            .collect();
        testing::system_execute(&pool, "UPDATE jobs SET status = 'open', opened_at = now()").await;

        let mut tx = testing::tenant_tx_without_row_level_security(&pool, org).await;
        let own = create(&mut tx, first, jobs[0], referrer, now)
            .await
            .unwrap();
        let sibling = create(&mut tx, second, jobs[1], referrer, now)
            .await
            .unwrap();
        assert!(matches!(
            create(&mut tx, first, jobs[1], referrer, now).await,
            Err(CreateError::NotFound)
        ));
        for (application, link) in applications.iter().zip([&own, &sibling]) {
            sqlx::query(
                "UPDATE applications SET source = 'referral', referral_link_id = $1 WHERE id = $2",
            )
            .bind(link.id.as_uuid())
            .bind(application.application_id)
            .execute(tx.conn())
            .await
            .unwrap();
        }

        for (unit, link) in [(first, &own), (second, &sibling)] {
            let listed = list(&mut tx, unit, referrer, None, 10).await.unwrap();
            let listed: Vec<_> = listed
                .items
                .iter()
                .map(|item| (item.id, item.applications))
                .collect();
            assert!(listed == [(link.id, 1)], "the list of {unit}");
        }

        assert_eq!(
            resolve(&mut tx, first, jobs[0], &own.code).await.unwrap(),
            Some(own.id)
        );
        assert_eq!(
            resolve(&mut tx, second, jobs[0], &own.code).await.unwrap(),
            None
        );
        let asked: Vec<Uuid> = applications.iter().map(|a| a.application_id).collect();
        let named = referrers(&mut tx, first, &asked).await.unwrap();
        assert_eq!(named.keys().collect::<Vec<_>>(), [&asked[0]]);
        tx.commit().await.unwrap();

        let mut tx = testing::tenant_tx_without_row_level_security(&pool, other).await;
        for unit in [first, other_unit] {
            assert!(
                list(&mut tx, unit, referrer, None, 10)
                    .await
                    .unwrap()
                    .items
                    .is_empty()
            );
            assert_eq!(
                resolve(&mut tx, unit, jobs[0], &own.code).await.unwrap(),
                None
            );
            assert!(referrers(&mut tx, unit, &asked).await.unwrap().is_empty());
        }
        assert!(matches!(
            create(&mut tx, first, jobs[0], referrer, now).await,
            Err(CreateError::NotFound)
        ));
        tx.commit().await.unwrap();

        let ran = testing::recorded_queries();
        for query in QUERIES {
            assert!(ran.contains(query), "not exercised by this test:\n{query}");
        }
    }

    #[test]
    fn a_new_code_has_the_stored_form_and_is_not_repeated() {
        let (first, second) = (new_code(), new_code());
        assert!(has_code_form(&first) && has_code_form(&second));
        assert_ne!(first, second);
    }

    #[test]
    fn text_without_the_form_of_a_code_is_no_code() {
        for code in [
            "",
            "short",
            "aaaaaaaaaaaaaaaaaaaaa\0",
            "aaaaaaaaaaaaaaaaaaaaaaa",
        ] {
            assert!(!has_code_form(code));
        }
    }
}
