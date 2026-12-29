//! The network bucket of a public submission (analytics and spam spec §8.3, ADR 0021 A5): a
//! keyed digest of the organization, the unit, the network prefix, and the UTC date. The address
//! and the prefix are never stored, logged, or passed to a job.

use std::fmt;
use std::net::IpAddr;

use base64::Engine as _;
use hmac::{Hmac, Mac};
use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use sha2::Sha256;
use sqlx::PgPool;
use subtle::ConstantTimeEq;

use crate::config::{ConfigError, lookup_var};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, OrganizationId};
use crate::repo::{micros, tenant_sql};
use crate::secret::Secret;
use crate::tenancy::{SystemTx, TenantTx};

use super::rules::Applicant;
use super::synthetic_detector::{CLUSTER_MAX_MEMBERS, NETWORK_BURST_WINDOW_MINUTES};

/// The variable that holds the key: at least 32 random bytes, base64.
pub const KEY_VARIABLE: &str = "SPAM_NETWORK_KEY";
/// How long a mark is read. The sweep deletes it afterwards.
pub const MARK_RETENTION_HOURS: i64 = 72;
/// Underway queue of the hourly sweep of old marks.
pub const SWEEP_QUEUE: &str = "spam.network_marks_sweep";
/// The marks one transaction of the sweep deletes.
const SWEEP_BATCH: i64 = 10_000;

const DOMAIN: &[u8] = b"veytor/spam-network/v1";

/// The key of the network buckets. `Debug` shows nothing.
#[derive(Clone)]
pub struct NetworkKey(Secret<Vec<u8>>);

impl fmt::Debug for NetworkKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("NetworkKey([REDACTED])")
    }
}

impl PartialEq for NetworkKey {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.0.expose().ct_eq(other.0.expose()))
    }
}

impl Eq for NetworkKey {}

/// One network on one day, for one unit. `Debug` shows nothing, and it has no `Display` and no
/// `Serialize`, so it cannot reach a log, a response, or a job payload.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct NetworkBucket([u8; 32]);

impl NetworkBucket {
    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for NetworkBucket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("NetworkBucket([REDACTED])")
    }
}

/// `u32_be(len(x)) ‖ x` (ADR 0010 §2).
fn field(mac: &mut Hmac<Sha256>, value: &[u8]) {
    let len = u32::try_from(value.len()).expect("a digest input is shorter than 4 GiB");
    mac.update(&len.to_be_bytes());
    mac.update(value);
}

fn decode(raw: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD
        .decode(raw.trim())
        .ok()
}

impl NetworkKey {
    /// Reads `SPAM_NETWORK_KEY`. It is refused when missing, shorter than 32 bytes, or the same
    /// bytes as `identity_digest_key`. No error carries the value.
    pub fn configured(
        lookup: &impl Fn(&str) -> Option<String>,
        identity_digest_key: &Secret<String>,
    ) -> Result<Self, ConfigError> {
        let raw = Secret::new(
            lookup_var(lookup, KEY_VARIABLE).ok_or(ConfigError::Missing { name: KEY_VARIABLE })?,
        );
        let invalid = ConfigError::Invalid { name: KEY_VARIABLE };
        let key = Self::parse(raw.expose()).ok_or_else(|| invalid.clone())?;
        if decode(identity_digest_key.expose()).as_ref() == Some(key.0.expose()) {
            return Err(invalid);
        }
        Ok(key)
    }

    /// The key `raw` holds, when it is base64 of at least 32 bytes.
    pub fn parse(raw: &str) -> Option<Self> {
        decode(raw)
            .filter(|bytes| bytes.len() >= 32)
            .map(|bytes| Self(Secret::new(bytes)))
    }

    /// The bucket of a submission from `ip` at `at`, or `None` for an unspecified address.
    pub(crate) fn bucket(
        &self,
        organization: OrganizationId,
        unit: BusinessUnitId,
        ip: IpAddr,
        at: Timestamp,
    ) -> Option<NetworkBucket> {
        if ip.is_unspecified() {
            return None;
        }
        // The family, then the /24 or the /48.
        let prefix = match ip.to_canonical() {
            IpAddr::V4(v4) => [&[4][..], &v4.octets()[..3]].concat(),
            IpAddr::V6(v6) => [&[6][..], &v6.octets()[..6]].concat(),
        };
        let mut mac = Hmac::<Sha256>::new_from_slice(self.0.expose())
            .expect("HMAC takes a key of any length");
        field(&mut mac, DOMAIN);
        mac.update(organization.as_uuid().as_bytes());
        mac.update(unit.as_uuid().as_bytes());
        field(&mut mac, &prefix);
        field(
            &mut mac,
            at.to_zoned(TimeZone::UTC).date().to_string().as_bytes(),
        );
        Some(NetworkBucket(mac.finalize().into_bytes().into()))
    }
}

/// The oldest `created_at` a read at `now` may use.
fn oldest(now: Timestamp) -> Timestamp {
    now.checked_sub(SignedDuration::from_hours(MARK_RETENTION_HOURS))
        .unwrap_or(Timestamp::MIN)
}

/// The one reader of marks: the applications of other candidates whose confirmed submission
/// shares a bucket with one of `own`'s, within the burst window. No bucket leaves the database.
const PARTNERS: &str = "\
SELECT DISTINCT a.created_at, a.id AS application_id, a.candidate_id, a.job_id
FROM intake_network_marks mine
JOIN application_submissions s ON s.organization_id = mine.organization_id
    AND s.id = mine.submission_id AND s.business_unit_id = mine.business_unit_id
    AND s.confirmed_at IS NOT NULL
JOIN intake_network_marks other ON other.organization_id = mine.organization_id
    AND other.business_unit_id = mine.business_unit_id
    AND other.network_bucket = mine.network_bucket
    AND other.created_at BETWEEN mine.created_at - make_interval(mins => $6)
        AND mine.created_at + make_interval(mins => $6)
    AND other.created_at >= to_timestamp($5::float8 / 1000000)
JOIN application_submissions theirs ON theirs.organization_id = other.organization_id
    AND theirs.id = other.submission_id AND theirs.business_unit_id = other.business_unit_id
    AND theirs.confirmed_at IS NOT NULL
JOIN applications a ON a.organization_id = theirs.organization_id
    AND a.business_unit_id = theirs.business_unit_id AND a.id = theirs.application_id
JOIN candidates c ON c.organization_id = a.organization_id
    AND c.business_unit_id = a.business_unit_id AND c.id = a.candidate_id
WHERE /*tenant*/mine.organization_id = $1 AND mine.business_unit_id = $2
    AND s.application_id = $3 AND mine.created_at >= to_timestamp($5::float8 / 1000000)
    AND a.candidate_id <> $4 AND c.anonymized_at IS NULL
    AND (NOT EXISTS (SELECT 1 FROM spam_cluster_members r
            JOIN spam_clusters k ON k.organization_id = r.organization_id AND k.id = r.cluster_id
            WHERE r.organization_id = $1 AND r.application_id = a.id
                AND k.status IN ('dismissed', 'confirmed_spam'))
        OR EXISTS (SELECT 1 FROM spam_cluster_members e
            WHERE e.organization_id = $1 AND e.application_id = a.id
                AND e.confirmed_spam_evidence))
ORDER BY a.created_at, a.id
LIMIT $7";

/// The network partners of `own` at `now` (§8.4 rule 2).
pub(crate) async fn partners(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    own: Applicant,
    now: Timestamp,
) -> Result<Vec<Applicant>, DbError> {
    let organization = tx.organization_id().as_uuid();
    Ok(sqlx::query_as(&tenant_sql(PARTNERS))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(own.application_id)
        .bind(own.candidate_id)
        .bind(micros(oldest(now)))
        .bind(i32::try_from(NETWORK_BURST_WINDOW_MINUTES).unwrap_or(i32::MAX))
        .bind(i64::try_from(CLUSTER_MAX_MEMBERS).unwrap_or(i64::MAX))
        .fetch_all(tx.conn())
        .await?)
}

/// The system-scope sweep: deletes every organization's marks older than
/// [`MARK_RETENTION_HOURS`] at `now`, one batch a transaction, until a batch is short. Returns
/// how many it deleted.
pub async fn sweep(pool: &PgPool, now: Timestamp) -> Result<u64, DbError> {
    let mut deleted = 0;
    loop {
        let mut tx = SystemTx::begin_read_committed(pool).await?;
        let batch = sqlx::query(
            "DELETE FROM intake_network_marks WHERE submission_id IN (
                 SELECT submission_id FROM intake_network_marks
                 WHERE created_at < to_timestamp($1::float8 / 1000000)
                 ORDER BY created_at LIMIT $2 FOR UPDATE SKIP LOCKED)",
        )
        .bind(micros(oldest(now)))
        .bind(SWEEP_BATCH)
        .execute(tx.conn())
        .await?
        .rows_affected();
        tx.commit().await?;
        deleted += batch;
        if batch < SWEEP_BATCH.unsigned_abs() {
            return Ok(deleted);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "QkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkI=";

    fn identity() -> Secret<String> {
        Secret::new("QUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUE=".to_owned())
    }

    fn configured(value: Option<&str>) -> Result<NetworkKey, ConfigError> {
        NetworkKey::configured(&|_| value.map(str::to_owned), &identity())
    }

    #[test]
    fn a_missing_short_or_reused_key_is_refused() {
        assert_eq!(
            configured(None),
            Err(ConfigError::Missing { name: KEY_VARIABLE })
        );
        for value in ["not base64!", "c2hvcnQ=", identity().expose()] {
            assert_eq!(
                configured(Some(value)),
                Err(ConfigError::Invalid { name: KEY_VARIABLE }),
                "{value}"
            );
        }
        assert!(configured(Some(KEY)).is_ok());
    }

    #[test]
    fn a_bucket_is_one_prefix_of_one_unit_on_one_day() {
        let key = NetworkKey::parse(KEY).unwrap();
        let (org, unit) = (OrganizationId::new(), BusinessUnitId::new());
        let morning: Timestamp = "2026-12-01T00:00:00Z".parse().unwrap();
        let night: Timestamp = "2026-12-01T23:59:59Z".parse().unwrap();
        let next: Timestamp = "2026-12-02T00:00:00Z".parse().unwrap();
        let bucket = |ip: &str, at| key.bucket(org, unit, ip.parse().unwrap(), at);

        let base = bucket("203.0.113.7", morning);
        assert!(base.is_some());
        assert_eq!(bucket("203.0.113.250", night), base);
        assert_eq!(bucket("::ffff:203.0.113.9", morning), base);
        assert_ne!(bucket("203.0.114.7", morning), base);
        assert_ne!(bucket("203.0.113.7", next), base);
        assert_eq!(
            bucket("2001:db8:1:2::1", morning),
            bucket("2001:db8:1:ffff::2", morning)
        );
        assert_ne!(
            bucket("2001:db8:1::1", morning),
            bucket("2001:db8:2::1", morning)
        );
        assert_eq!(bucket("0.0.0.0", morning), None);
        let ip = "203.0.113.7".parse().unwrap();
        assert_ne!(key.bucket(org, BusinessUnitId::new(), ip, morning), base);
        assert_ne!(key.bucket(OrganizationId::new(), unit, ip, morning), base);
        assert_eq!(format!("{base:?}"), "Some(NetworkBucket([REDACTED]))");
    }
}
