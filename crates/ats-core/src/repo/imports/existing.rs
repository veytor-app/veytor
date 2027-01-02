//! What the planner reads from the database (migration importer spec §6.4). It takes no lock and
//! opens no transaction: the commit worker locks the holders and reads again (ADR 0024 A1).

use std::collections::{BTreeMap, BTreeSet};

use uuid::Uuid;

use super::unknown;
use crate::country_packs::{CountryCode, NoticeLocale};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, ImportBatchId, JobId, PipelineStageId};
use crate::imports::model::{RowError, RowErrorCode, RowTaxId};
use crate::imports::{CheckedRow, EarlierLine, Existing, ExistingCandidate};
use crate::privacy::notice::NoticeStatus;
use crate::repo::tenant_sql;
use crate::tenancy::TenantTx;

/// The keys, lines or candidates one statement takes.
const KEYS_PER_STATEMENT: usize = 1_000;

/// One probe of a key's unique index for each key, whatever the statistics say: the `OFFSET 0`
/// keeps the planner from turning the lateral query into a join over the unit's candidates.
macro_rules! key_lookup {
    ($condition:literal) => {
        concat!(
            "SELECT held.id FROM unnest($3) AS k(key)
CROSS JOIN LATERAL (
    SELECT id FROM candidates
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND anonymized_at IS NULL
        AND ",
            $condition,
            " = k.key
    OFFSET 0
) held"
        )
    };
}

const BY_EMAIL: &str = key_lookup!("email");
const BY_PHONE: &str = key_lookup!("phone");
const BY_LINKEDIN_URL: &str = key_lookup!("linkedin_url");
const BY_TAX_ID: &str = key_lookup!("tax_id_digest");

#[derive(sqlx::FromRow)]
struct CandidateRecord {
    id: Uuid,
    full_name: String,
    email: Option<String>,
    phone: Option<String>,
    linkedin_url: Option<String>,
    tax_id_kind: Option<String>,
    tax_id_digest: Option<Vec<u8>>,
    country_code: Option<String>,
    locale: String,
    privacy_notice_status: Option<String>,
    deferred_notice_due_at: Option<i64>,
}

impl TryFrom<CandidateRecord> for ExistingCandidate {
    type Error = DbError;

    fn try_from(r: CandidateRecord) -> Result<Self, DbError> {
        Ok(Self {
            id: CandidateId::from_uuid(r.id),
            full_name: r.full_name,
            email: r.email,
            phone: r.phone,
            linkedin_url: r.linkedin_url,
            tax_id: r
                .tax_id_kind
                .zip(r.tax_id_digest)
                .map(|(kind, digest)| RowTaxId {
                    kind,
                    digest: hex::encode(digest),
                }),
            country: r
                .country_code
                .map(|code| CountryCode::parse(&code).ok_or_else(|| unknown("country")))
                .transpose()?,
            locale: NoticeLocale::parse(&r.locale).ok_or_else(|| unknown("locale"))?,
            notice: r
                .privacy_notice_status
                .map(|status| NoticeStatus::parse(&status).ok_or_else(|| unknown("notice")))
                .transpose()?,
            deferred_notice_due_at: r.deferred_notice_due_at.map(crate::repo::from_micros),
            applications: BTreeMap::new(),
        })
    }
}

/// The distinct values that `key` takes from the rows.
fn distinct<T: Ord>(rows: &[CheckedRow], key: impl Fn(&CheckedRow) -> Option<T>) -> Vec<T> {
    rows.iter()
        .filter_map(key)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Adds to `found` the unit's candidates that hold one of `keys`.
async fn holders<T>(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    lookup: &'static str,
    keys: &[T],
    found: &mut BTreeSet<Uuid>,
) -> Result<(), DbError>
where
    T: Clone + Send + Sync + 'static,
    Vec<T>: for<'q> sqlx::Encode<'q, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>,
{
    let organization = tx.organization_id().as_uuid();
    for chunk in keys.chunks(KEYS_PER_STATEMENT) {
        let ids: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(lookup))
            .bind(organization)
            .bind(unit.as_uuid())
            .bind(chunk.to_vec())
            .fetch_all(tx.conn())
            .await?;
        found.extend(ids);
    }
    Ok(())
}

/// The holders of the rows' keys, with their applications to the jobs the rows name.
async fn candidates(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    rows: &[CheckedRow],
) -> Result<Vec<ExistingCandidate>, DbError> {
    const CANDIDATES: &str = "SELECT c.id, c.full_name, c.email, c.phone, c.linkedin_url,
    c.tax_id_kind, c.tax_id_digest, c.country_code, c.locale, c.privacy_notice_status,
    (extract(epoch FROM p.privacy_notice_due_at) * 1000000)::bigint AS deferred_notice_due_at
FROM candidates c
LEFT JOIN candidate_sourcing_profiles p ON p.organization_id = c.organization_id
    AND p.business_unit_id = c.business_unit_id AND p.candidate_id = c.id
WHERE /*tenant*/c.organization_id = $1 AND c.business_unit_id = $2 AND c.anonymized_at IS NULL
    AND c.id = ANY($3)";
    const APPLICATIONS: &str = "SELECT candidate_id, job_id, current_stage_id
FROM applications
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = ANY($3)
    AND candidate_id = ANY($4)";
    let mut found = BTreeSet::new();
    let emails = distinct(rows, |row| row.values.email.clone());
    holders(tx, unit, BY_EMAIL, &emails, &mut found).await?;
    let phones = distinct(rows, |row| row.values.phone.clone());
    holders(tx, unit, BY_PHONE, &phones, &mut found).await?;
    let urls = distinct(rows, |row| row.values.linkedin_url.clone());
    holders(tx, unit, BY_LINKEDIN_URL, &urls, &mut found).await?;
    let digests = distinct(rows, |row| {
        hex::decode(&row.values.tax_id.as_ref()?.digest).ok()
    });
    holders(tx, unit, BY_TAX_ID, &digests, &mut found).await?;

    let organization = tx.organization_id().as_uuid();
    let jobs = distinct(rows, |row| row.values.job_id.map(JobId::as_uuid));
    let found: Vec<Uuid> = found.into_iter().collect();
    let mut candidates = BTreeMap::new();
    for chunk in found.chunks(KEYS_PER_STATEMENT) {
        let records = sqlx::query_as::<_, CandidateRecord>(&tenant_sql(CANDIDATES))
            .bind(organization)
            .bind(unit.as_uuid())
            .bind(chunk)
            .fetch_all(tx.conn())
            .await?;
        for record in records {
            candidates.insert(record.id, ExistingCandidate::try_from(record)?);
        }
        if jobs.is_empty() {
            continue;
        }
        let applications: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(&tenant_sql(APPLICATIONS))
            .bind(organization)
            .bind(unit.as_uuid())
            .bind(&jobs)
            .bind(chunk)
            .fetch_all(tx.conn())
            .await?;
        for (candidate, job, stage) in applications {
            if let Some(candidate) = candidates.get_mut(&candidate) {
                candidate
                    .applications
                    .insert(JobId::from_uuid(job), PipelineStageId::from_uuid(stage));
            }
        }
    }
    Ok(candidates.into_values().collect())
}

/// What other batches of the same file and mapping did with the rows' lines (§6.4 rule 1).
async fn earlier_lines(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    batch: ImportBatchId,
    file_digest: &[u8],
    mapping_digest: &[u8],
    rows: &[CheckedRow],
) -> Result<BTreeMap<u64, EarlierLine>, DbError> {
    const EARLIER: &str = "SELECT r.line, r.committed_action, r.committed_errors
FROM import_batches b
JOIN import_rows r ON r.organization_id = b.organization_id
    AND r.business_unit_id = b.business_unit_id AND r.batch_id = b.id
WHERE /*tenant*/b.organization_id = $1 AND b.business_unit_id = $2 AND b.id <> $3
    AND b.file_digest = $4 AND b.mapping_digest = $5 AND r.line = ANY($6)
    AND (r.committed_action IN ('created', 'merged', 'skipped')
        OR r.committed_errors @> '[{\"code\": \"candidate.phone_match_unconfirmed\"}]')
ORDER BY b.created_at, b.id";
    let organization = tx.organization_id().as_uuid();
    let lines = distinct(rows, |row| i64::try_from(row.line).ok());
    let mut earlier = BTreeMap::new();
    for chunk in lines.chunks(KEYS_PER_STATEMENT) {
        let found: Vec<(i64, String, sqlx::types::Json<Vec<RowError>>)> =
            sqlx::query_as(&tenant_sql(EARLIER))
                .bind(organization)
                .bind(unit.as_uuid())
                .bind(batch.as_uuid())
                .bind(file_digest)
                .bind(mapping_digest)
                .bind(chunk)
                .fetch_all(tx.conn())
                .await?;
        for (line, action, errors) in found {
            let line = line.unsigned_abs();
            if action != "error" {
                earlier.insert(line, EarlierLine::Applied);
                continue;
            }
            let refusal = errors
                .0
                .iter()
                .find(|error| error.code == RowErrorCode::PhoneMatchUnconfirmed);
            if let Some(refusal) = refusal
                && earlier.get(&line) != Some(&EarlierLine::Applied)
            {
                earlier.insert(
                    line,
                    EarlierLine::PhoneUnconfirmed {
                        candidate_id: refusal.candidate_id,
                        holder_line: refusal.holder_line,
                    },
                );
            }
        }
    }
    forget_erased(tx, unit, &mut earlier).await?;
    Ok(earlier)
}

/// Drops the holder that a refusal names when it has been erased since: the refusal repeats
/// without it, and the line is not decided again, which could create the erased person anew.
async fn forget_erased(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    earlier: &mut BTreeMap<u64, EarlierLine>,
) -> Result<(), DbError> {
    const PRESENT: &str = "SELECT id FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND anonymized_at IS NULL
    AND id = ANY($3)";
    let named: Vec<Uuid> = earlier
        .values()
        .filter_map(|line| match line {
            EarlierLine::PhoneUnconfirmed { candidate_id, .. } => {
                candidate_id.map(CandidateId::as_uuid)
            }
            EarlierLine::Applied => None,
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let organization = tx.organization_id().as_uuid();
    let mut present = BTreeSet::new();
    for chunk in named.chunks(KEYS_PER_STATEMENT) {
        let found: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(PRESENT))
            .bind(organization)
            .bind(unit.as_uuid())
            .bind(chunk)
            .fetch_all(tx.conn())
            .await?;
        present.extend(found);
    }
    for line in earlier.values_mut() {
        if let EarlierLine::PhoneUnconfirmed { candidate_id, .. } = line
            && candidate_id.is_some_and(|id| !present.contains(&id.as_uuid()))
        {
            *candidate_id = None;
        }
    }
    Ok(())
}

/// The stored data that decides `rows`, for one row of a commit or a whole file of a preview.
/// `batch` is the batch that plans them; its own lines are not earlier ones.
pub async fn load_existing(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    batch: ImportBatchId,
    file_digest: &[u8],
    mapping_digest: &[u8],
    rows: &[CheckedRow],
) -> Result<Existing, DbError> {
    Ok(Existing {
        candidates: candidates(tx, unit, rows).await?,
        applied: earlier_lines(tx, unit, batch, file_digest, mapping_digest, rows).await?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use crate::testing::{self, TestDatabase};

    #[tokio::test]
    async fn each_key_lookup_uses_the_index_of_its_key_under_row_level_security() {
        let database = TestDatabase::create().await;
        let pool = db::connect(&database.settings()).await.unwrap();
        db::migrate(&pool).await.unwrap();
        let (org, _) = testing::create_organization(&pool, "importer").await;
        let unit = testing::create_business_unit(&pool, org, "EU unit").await;
        // Enough holders of every key that reading the unit's candidates costs more than a probe.
        let seed = format!(
            "INSERT INTO candidates (id, organization_id, business_unit_id, full_name, email,
                 phone, phone_digest, linkedin_url, tax_id_kind, tax_id_digest, created_by,
                 last_activity_at, retention_until, created_at)
             SELECT gen_random_uuid(), '{}', '{}', 'Ada Example', 'p' || n || '@example.test',
                 '+4915' || (10000000 + n), sha256(n::text::bytea),
                 'https://www.linkedin.com/in/p-' || n, 'cpf', sha256(n::text::bytea),
                 jsonb_build_object('kind', 'user', 'id', gen_random_uuid()), now(), now(), now()
             FROM generate_series(1, 3000) AS n",
            org.as_uuid(),
            unit.as_uuid()
        );
        testing::system_execute(&pool, &seed).await;
        testing::system_execute(&pool, "ANALYZE candidates").await;
        for (lookup, key_type, index) in [
            (BY_EMAIL, "text[]", "candidates_unit_email_idx"),
            (BY_PHONE, "text[]", "candidates_unit_phone_idx"),
            (BY_LINKEDIN_URL, "text[]", "candidates_unit_linkedin_idx"),
            (BY_TAX_ID, "bytea[]", "candidates_unit_tax_id_idx"),
        ] {
            let mut tx = testing::tenant_tx(&pool, org).await;
            let explain = format!(
                "EXPLAIN {}",
                tenant_sql(lookup).replace("unnest($3)", &format!("unnest($3::{key_type})"))
            );
            let query = sqlx::query_scalar(&explain)
                .bind(org.as_uuid())
                .bind(unit.as_uuid());
            let query = if key_type == "bytea[]" {
                query.bind(Vec::<Vec<u8>>::new())
            } else {
                query.bind(Vec::<String>::new())
            };
            let plan: Vec<String> = query.fetch_all(tx.conn()).await.unwrap();
            let plan = plan.join("\n");
            assert!(plan.contains(index), "{index}:\n{plan}");
        }
    }
}
