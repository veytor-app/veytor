//! `candidates`, read and changed through the caller's own tenant transaction.
//!
//! A candidate belongs to one business unit. Every function takes that unit, and every query
//! filters on both the transaction's organization and the unit (REL-01, consent and privacy spec
//! §4): a candidate of another unit, even of the same organization, is not there.

use std::fmt;

use jiff::Timestamp;
use serde_json::json;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::candidates::identity::{Digest, DigestKeys, KeyKind, LookupQuery, ProofKind};
use crate::candidates::preferences::{DesiredPay, JobPreferences};
use crate::candidates::{ListCursor, StoredTaxId, ValidCandidate};
use crate::country_packs::{CountryCode, NoticeLocale};
use crate::db::DbError;
use crate::ids::{ApiKeyId, BusinessUnitId, CandidateId, UserId};
use crate::jobs::SalaryPeriod;
use crate::privacy::notice::{NoticeOutcome, NoticeStatus, PublicNotice};
use crate::repo::{from_micros, micros, record_query, tenant_sql};
use crate::tenancy::TenantTx;

/// The principal that created a candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreatedBy {
    User(UserId),
    ApiKey(ApiKeyId),
    /// A candidate that a confirmation created is created by itself.
    Candidate(CandidateId),
}

impl CreatedBy {
    /// The same principal as the compliance audit trail names it.
    pub(crate) fn actor(self) -> crate::privacy::audit::Actor {
        use crate::privacy::audit::Actor;
        match self {
            Self::User(id) => Actor::User(id),
            Self::ApiKey(id) => Actor::ApiKey(id),
            Self::Candidate(id) => Actor::Candidate(id),
        }
    }

    pub(crate) fn to_json(self) -> String {
        match self {
            Self::User(id) => json!({ "kind": "user", "id": id }),
            Self::ApiKey(id) => json!({ "kind": "api_key", "id": id }),
            Self::Candidate(id) => json!({ "kind": "candidate", "id": id }),
        }
        .to_string()
    }

    /// [`Self::from_json`] for a record that only staff write, such as a job: the database
    /// refuses a candidate there.
    pub(crate) fn staff_from_json(text: &str) -> Option<Self> {
        Self::from_json(text).filter(|by| !matches!(by, Self::Candidate(_)))
    }

    pub(crate) fn from_json(text: &str) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_str(text).ok()?;
        let id = Uuid::try_parse(value.get("id")?.as_str()?).ok()?;
        match value.get("kind")?.as_str()? {
            "user" => Some(Self::User(UserId::from_uuid(id))),
            "api_key" => Some(Self::ApiKey(ApiKeyId::from_uuid(id))),
            "candidate" => Some(Self::Candidate(CandidateId::from_uuid(id))),
            _ => None,
        }
    }
}

/// A candidate of one business unit of the caller's organization. Every PII field is `None`
/// once the candidate is anonymized, and only then: a live candidate has a name and at least one
/// of the four identity keys, and may have no email (ADR 0010 section 1).
#[derive(Clone, PartialEq, Eq)]
pub struct Candidate {
    pub id: CandidateId,
    pub business_unit_id: BusinessUnitId,
    pub full_name: Option<String>,
    pub email: Option<String>,
    pub phone: Option<String>,
    /// The kind and keyed digest of the person tax ID; the value is never stored.
    pub tax_id: Option<StoredTaxId>,
    pub linkedin_url: Option<String>,
    pub postal_code: Option<String>,
    pub country: Option<CountryCode>,
    pub locale: NoticeLocale,
    /// States nothing once anonymized.
    pub job_preferences: JobPreferences,
    /// `None` for a candidate who was never owed a privacy notice.
    pub privacy_notice: Option<PublicNotice>,
    pub created_by: CreatedBy,
    /// Incremented by every write that changes or clears the phone (ADR 0010 section 6).
    pub phone_revision: i32,
    /// When the phone was enrolled or last used to sign in (ADR 0010 section 5, **Enrollment**);
    /// `None` for a phone nobody proved or checked, and for none.
    pub phone_enrolled_at: Option<Timestamp>,
    pub last_activity_at: Timestamp,
    pub retention_until: Timestamp,
    pub anonymized_at: Option<Timestamp>,
    pub created_at: Timestamp,
}

impl Candidate {
    pub fn is_anonymized(&self) -> bool {
        self.anonymized_at.is_some()
    }

    /// The candidate's fields as stored: `None` for an anonymized candidate and for nothing else.
    /// A live candidate without an email returns `Some` (ADR 0010 section 1).
    pub fn fields(&self) -> Option<ValidCandidate> {
        if self.is_anonymized() {
            return None;
        }
        Some(ValidCandidate {
            full_name: self.full_name.clone()?,
            email: self.email.clone(),
            phone: self.phone.clone(),
            tax_id: self.tax_id.clone(),
            linkedin_url: self.linkedin_url.clone(),
            postal_code: self.postal_code.clone(),
            country: self.country,
            locale: self.locale,
        })
    }

    /// Where the next page of a list that ends with this candidate starts.
    pub fn cursor(&self) -> ListCursor {
        ListCursor {
            created_at: self.created_at,
            id: self.id,
        }
    }
}

impl fmt::Debug for Candidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Personal data: never in a log line or a panic message.
        let redacted = |value: &Option<String>| value.as_ref().map(|_| "[REDACTED]");
        f.debug_struct("Candidate")
            .field("id", &self.id)
            .field("business_unit_id", &self.business_unit_id)
            .field("full_name", &redacted(&self.full_name))
            .field("email", &redacted(&self.email))
            .field("phone", &redacted(&self.phone))
            .field("tax_id", &self.tax_id)
            .field("linkedin_url", &redacted(&self.linkedin_url))
            .field("postal_code", &redacted(&self.postal_code))
            .field("country", &self.country)
            .field("locale", &self.locale)
            .field("job_preferences", &self.job_preferences)
            .field("privacy_notice", &self.privacy_notice)
            .field("created_by", &self.created_by)
            .field("phone_revision", &self.phone_revision)
            .field("phone_enrolled_at", &self.phone_enrolled_at)
            .field("last_activity_at", &self.last_activity_at)
            .field("retention_until", &self.retention_until)
            .field("anonymized_at", &self.anonymized_at)
            .field("created_at", &self.created_at)
            .finish()
    }
}

/// Writing a candidate failed.
#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    /// Another candidate of the unit that is not anonymized holds this key: the unique index of
    /// that key fired (the backstop of two writes at the same moment, ADR 0010 section 3).
    #[error("a candidate of this business unit already holds this key")]
    KeyHeld(KeyKind),
    #[error(transparent)]
    Database(#[from] DbError),
}

/// The key a unique index of `candidates` guards.
fn index_key(constraint: &str) -> Option<KeyKind> {
    match constraint {
        "candidates_unit_email_idx" => Some(KeyKind::Email),
        "candidates_unit_phone_idx" => Some(KeyKind::Phone),
        "candidates_unit_tax_id_idx" => Some(KeyKind::TaxId),
        "candidates_unit_linkedin_idx" => Some(KeyKind::LinkedinUrl),
        _ => None,
    }
}

impl From<sqlx::Error> for WriteError {
    fn from(err: sqlx::Error) -> Self {
        if let sqlx::Error::Database(db) = &err
            && let Some(key) = db.constraint().and_then(index_key)
        {
            return Self::KeyHeld(key);
        }
        Self::Database(err.into())
    }
}

/// A stored key of another candidate of the unit that a write would collide with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct KeyHolder {
    pub key: KeyKind,
    pub candidate_id: CandidateId,
}

/// The identity keys a write sets, as the unique indexes compare them.
#[derive(Clone, Copy)]
pub struct KeySet<'a> {
    pub email: Option<&'a str>,
    pub phone: Option<&'a str>,
    pub tax_id_digests: &'a [Digest],
    pub linkedin_url: Option<&'a str>,
}

impl<'a> From<&'a ValidCandidate> for KeySet<'a> {
    fn from(candidate: &'a ValidCandidate) -> Self {
        Self {
            email: candidate.email.as_deref(),
            phone: candidate.phone.as_deref(),
            tax_id_digests: candidate
                .tax_id
                .as_ref()
                .map_or(&[], |tax_id| std::slice::from_ref(&tax_id.digest)),
            linkedin_url: candidate.linkedin_url.as_deref(),
        }
    }
}

/// The columns every `SELECT` reads, in the shape [`read`] expects.
macro_rules! columns {
    () => {
        "id, business_unit_id, full_name, email, phone, tax_id_kind, tax_id_digest, linkedin_url,
       postal_code, country_code, locale, created_by::text AS created_by,
       desired_pay_min_cents, desired_pay_currency, desired_pay_period, desired_contract_types,
       privacy_notice_status, privacy_notice_outcome, phone_revision,
       (extract(epoch FROM phone_enrolled_at) * 1000000)::bigint AS phone_enrolled_at,
       (extract(epoch FROM privacy_notice_due_at) * 1000000)::bigint AS privacy_notice_due_at,
       (extract(epoch FROM privacy_notice_at) * 1000000)::bigint AS privacy_notice_at,
       (extract(epoch FROM last_activity_at) * 1000000)::bigint AS last_activity_at,
       (extract(epoch FROM retention_until) * 1000000)::bigint AS retention_until,
       (extract(epoch FROM anonymized_at) * 1000000)::bigint AS anonymized_at,
       (extract(epoch FROM created_at) * 1000000)::bigint AS created_at"
    };
}

const GET: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3"
);

const GET_MANY: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = ANY($3)"
);

/// [`GET`], locking the row: every change to a candidate locks it first (spec §4, lock order).
const GET_FOR_UPDATE: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
FOR UPDATE"
);

/// [`GET_FOR_UPDATE`] for several candidates, locked in ascending ID order (ADR 0008 §3).
const GET_MANY_FOR_UPDATE: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = ANY($3)
ORDER BY id
FOR UPDATE"
);

const GET_FOR_SHARE: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
FOR SHARE"
);

const LIST: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
  AND ($3 OR anonymized_at IS NULL)
  AND ($4::bigint IS NULL OR (created_at, id) < (to_timestamp($4::float8 / 1000000), $5::uuid))
ORDER BY created_at DESC, id DESC
LIMIT $6"
);

const INSERT: &str = "\
INSERT INTO candidates (
    id, organization_id, business_unit_id, full_name, email, phone, country_code, locale,
    created_by, last_activity_at, retention_until, created_at, tax_id_kind, tax_id_digest,
    linkedin_url, phone_digest, postal_code
) VALUES ($3, $1, $2, $4, $5, $6, $7, $8, $9::jsonb, to_timestamp($10::float8 / 1000000),
    to_timestamp($11::float8 / 1000000), to_timestamp($17::float8 / 1000000), $12, $13, $14, $15, $16)";

const UPDATE: &str = "\
WITH previous AS (
    SELECT id, email, phone, phone_digest, country_code, postal_code, locale FROM candidates
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
      AND anonymized_at IS NULL
    FOR UPDATE
)
UPDATE candidates AS c
SET full_name = $4, email = $5, phone = $6, country_code = $7, locale = $8,
    last_activity_at = coalesce(to_timestamp($9::float8 / 1000000), c.last_activity_at),
    retention_until = coalesce(to_timestamp($10::float8 / 1000000), c.retention_until),
    tax_id_kind = $11, tax_id_digest = $12, linkedin_url = $13, phone_digest = $14,
    postal_code = $15,
    -- A change of the phone ends its enrollment and counts as a new revision (ADR 0010 section 6).
    phone_revision = c.phone_revision + (previous.phone IS DISTINCT FROM $6)::int,
    phone_enrolled_at = CASE WHEN previous.phone IS DISTINCT FROM $6 THEN NULL
                             ELSE c.phone_enrolled_at END,
    phone_enrollment_seq = CASE WHEN previous.phone IS DISTINCT FROM $6 THEN NULL
                                ELSE c.phone_enrollment_seq END
FROM previous
WHERE /*tenant*/c.organization_id = $1 AND c.business_unit_id = $2 AND c.id = previous.id
RETURNING previous.email IS DISTINCT FROM c.email AS email_changed,
          previous.phone IS DISTINCT FROM c.phone AS phone_changed,
          previous.phone_digest AS old_phone_digest,
          (previous.country_code, previous.postal_code, previous.locale)
              IS DISTINCT FROM (c.country_code, c.postal_code, c.locale) AS location_changed";

const SET_JOB_PREFERENCES: &str = "\
UPDATE candidates
SET desired_pay_min_cents = $4, desired_pay_currency = $5, desired_pay_period = $6,
    desired_contract_types = $7
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
  AND anonymized_at IS NULL";

/// The other candidates of the unit, not anonymized, that hold one of the keys of a write. Run in
/// the write's transaction before the write (ADR 0010 section 3); the unique indexes stay the
/// backstop for two writes at the same moment.
const CONFLICTS: &str = "\
SELECT id, email = $4 AS email, phone = $5 AS phone, tax_id_digest = ANY($6::bytea[]) AS tax_id,
       linkedin_url = $7 AS linkedin_url
FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND anonymized_at IS NULL
  AND ($3::uuid IS NULL OR id <> $3)
  AND (email = $4 OR phone = $5 OR tax_id_digest = ANY($6::bytea[]) OR linkedin_url = $7)
ORDER BY id";

/// [`CONFLICTS`] for many key sets at once. Each key set reads the holders through the unique
/// indexes, as one [`CONFLICTS`] does.
const CONFLICTS_OF: &str = "\
SELECT k.ordinal, held.id, held.phone, held.tax_id, held.linkedin_url
FROM unnest($3::uuid[], $4::text[], $5::bytea[], $6::text[])
     WITH ORDINALITY AS k(except_id, phone, tax_id, linkedin_url, ordinal)
CROSS JOIN LATERAL (
    SELECT id, phone = k.phone AS phone, tax_id_digest = k.tax_id AS tax_id,
           linkedin_url = k.linkedin_url AS linkedin_url
    FROM candidates
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND anonymized_at IS NULL
      AND id <> k.except_id
      AND (phone = k.phone OR tax_id_digest = k.tax_id OR linkedin_url = k.linkedin_url)
) held
ORDER BY k.ordinal, held.id";

const COUNTRIES: &str = "\
SELECT country_code FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND anonymized_at IS NULL
ORDER BY id
FOR UPDATE";

const SET_RETENTION: &str = "\
UPDATE candidates
SET retention_until = last_activity_at + make_interval(hours => $4 * 24)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
  AND country_code IS NOT DISTINCT FROM $3 AND anonymized_at IS NULL";

/// The queries of this module. The REL-01 test runs each of them through this module's
/// functions and proves they filter on both the organization and the unit.
pub const UNIT_QUERIES: [&str; 13] = [
    GET_MANY,
    CONFLICTS_OF,
    GET,
    GET_FOR_UPDATE,
    GET_MANY_FOR_UPDATE,
    GET_FOR_SHARE,
    LIST,
    INSERT,
    UPDATE,
    CONFLICTS,
    COUNTRIES,
    SET_RETENTION,
    SET_JOB_PREFERENCES,
];

/// The keyed digest of a phone that a write stores beside it, so the sending job finds the holders
/// of a number without the number (ADR 0010 section 5).
fn phone_digest(
    keys: &DigestKeys,
    organization: crate::ids::OrganizationId,
    phone: Option<&str>,
) -> Option<Digest> {
    phone.map(|phone| keys.proof_key_digest(organization, ProofKind::Phone, phone))
}

fn read(row: PgRow) -> Result<Candidate, DbError> {
    let country: Option<String> = row.try_get("country_code")?;
    let locale: String = row.try_get("locale")?;
    let created_by: String = row.try_get("created_by")?;
    let anonymized_at: Option<i64> = row.try_get("anonymized_at")?;
    let tax_id_kind: Option<String> = row.try_get("tax_id_kind")?;
    let tax_id_digest: Option<Vec<u8>> = row.try_get("tax_id_digest")?;
    let tax_id = match (tax_id_kind, tax_id_digest) {
        (Some(kind), Some(digest)) => Some(StoredTaxId {
            kind,
            digest: Digest::from_bytes(&digest).ok_or_else(|| unknown("tax_id_digest"))?,
        }),
        _ => None,
    };
    let notice_status: Option<String> = row.try_get("privacy_notice_status")?;
    let notice_outcome: Option<String> = row.try_get("privacy_notice_outcome")?;
    let notice_due_at: Option<i64> = row.try_get("privacy_notice_due_at")?;
    let notice_at: Option<i64> = row.try_get("privacy_notice_at")?;
    let privacy_notice = notice_status
        .map(|status| {
            Ok::<_, DbError>(PublicNotice {
                status: NoticeStatus::parse(&status)
                    .ok_or_else(|| unknown("privacy_notice_status"))?,
                outcome: notice_outcome
                    .map(|outcome| {
                        NoticeOutcome::parse(&outcome)
                            .ok_or_else(|| unknown("privacy_notice_outcome"))
                    })
                    .transpose()?,
                due_at: notice_due_at.map(from_micros),
                at: notice_at.map(from_micros),
            })
        })
        .transpose()?;
    let pay_min: Option<i64> = row.try_get("desired_pay_min_cents")?;
    let pay_currency: Option<String> = row.try_get("desired_pay_currency")?;
    let pay_period: Option<String> = row.try_get("desired_pay_period")?;
    let desired_pay = match (pay_min, pay_currency, pay_period) {
        (Some(min_cents), Some(currency), Some(period)) => Some(DesiredPay {
            min_cents,
            currency,
            period: SalaryPeriod::parse(&period).ok_or_else(|| unknown("desired_pay_period"))?,
        }),
        _ => None,
    };
    let job_preferences = JobPreferences {
        desired_pay,
        contract_types: row.try_get("desired_contract_types")?,
    };
    Ok(Candidate {
        job_preferences,
        id: CandidateId::from_uuid(row.try_get("id")?),
        business_unit_id: BusinessUnitId::from_uuid(row.try_get("business_unit_id")?),
        full_name: row.try_get("full_name")?,
        email: row.try_get("email")?,
        phone: row.try_get("phone")?,
        tax_id,
        linkedin_url: row.try_get("linkedin_url")?,
        postal_code: row.try_get("postal_code")?,
        country: country
            .map(|code| CountryCode::parse(&code).ok_or_else(|| unknown("country_code")))
            .transpose()?,
        locale: NoticeLocale::parse(&locale).ok_or_else(|| unknown("locale"))?,
        privacy_notice,
        created_by: CreatedBy::from_json(&created_by).ok_or_else(|| unknown("created_by"))?,
        phone_revision: row.try_get("phone_revision")?,
        phone_enrolled_at: row
            .try_get::<Option<i64>, _>("phone_enrolled_at")?
            .map(from_micros),
        last_activity_at: from_micros(row.try_get("last_activity_at")?),
        retention_until: from_micros(row.try_get("retention_until")?),
        anonymized_at: anonymized_at.map(from_micros),
        created_at: from_micros(row.try_get("created_at")?),
    })
}

/// One candidate of `unit`, anonymized or not, or `None` (also for a candidate of another unit
/// or organization).
pub async fn get(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: CandidateId,
) -> Result<Option<Candidate>, DbError> {
    fetch_one(tx, GET, unit, id).await
}

/// The candidates of `ids` that are of `unit`, in one statement, in no order and unlocked.
pub async fn get_many(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    ids: &[Uuid],
) -> Result<Vec<Candidate>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(GET_MANY))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(ids)
        .fetch_all(tx.conn())
        .await?;
    rows.into_iter().map(read).collect()
}

/// [`get`], locking the candidate's row until the transaction ends.
pub async fn get_for_update(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: CandidateId,
) -> Result<Option<Candidate>, DbError> {
    fetch_one(tx, GET_FOR_UPDATE, unit, id).await
}

/// Locks and reads the rows, in ascending ID order, in one statement. A missing ID has no row.
pub async fn get_many_for_update(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    ids: &[Uuid],
) -> Result<Vec<Candidate>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(GET_MANY_FOR_UPDATE))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(ids)
        .fetch_all(tx.conn())
        .await?;
    rows.into_iter().map(read).collect()
}

/// Reads the row under a shared lock until the transaction ends.
pub async fn get_for_share(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: CandidateId,
) -> Result<Option<Candidate>, DbError> {
    fetch_one(tx, GET_FOR_SHARE, unit, id).await
}

async fn fetch_one(
    tx: &mut TenantTx,
    query: &'static str,
    unit: BusinessUnitId,
    id: CandidateId,
) -> Result<Option<Candidate>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(query))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.map(read).transpose()
}

/// Up to `limit` candidates of `unit`, newest first, starting after `after`. Anonymized
/// candidates only when `include_anonymized`.
pub async fn list(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    include_anonymized: bool,
    after: Option<ListCursor>,
    limit: u32,
) -> Result<Vec<Candidate>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(LIST))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(include_anonymized)
        .bind(after.map(|cursor| micros(cursor.created_at)))
        .bind(after.map(|cursor| cursor.id.as_uuid()))
        .bind(i64::from(limit))
        .fetch_all(tx.conn())
        .await?;
    rows.into_iter().map(read).collect()
}

/// Creates a candidate of `unit` in the transaction's organization, with its last activity at
/// `now`.
#[allow(clippy::too_many_arguments)]
pub async fn create(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    unit: BusinessUnitId,
    id: CandidateId,
    candidate: &ValidCandidate,
    created_by: CreatedBy,
    now: Timestamp,
    retention_until: Timestamp,
) -> Result<Candidate, WriteError> {
    let dates = Dates {
        last_activity_at: now,
        retention_until,
    };
    create_dated(tx, keys, unit, id, candidate, created_by, now, dates).await
}

/// A candidate's last activity and the retention date counted from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dates {
    pub last_activity_at: Timestamp,
    pub retention_until: Timestamp,
}

/// [`create`], for a candidate whose last activity is not the time of the write, `now`.
#[allow(clippy::too_many_arguments)]
pub async fn create_dated(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    unit: BusinessUnitId,
    id: CandidateId,
    candidate: &ValidCandidate,
    created_by: CreatedBy,
    now: Timestamp,
    dates: Dates,
) -> Result<Candidate, WriteError> {
    let organization_id = tx.organization_id();
    let phone_digest = phone_digest(keys, organization_id, candidate.phone.as_deref());
    record_query(INSERT);
    sqlx::query(INSERT)
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .bind(&candidate.full_name)
        .bind(candidate.email.as_deref())
        .bind(candidate.phone.as_deref())
        .bind(candidate.country.map(CountryCode::as_str))
        .bind(candidate.locale.as_str())
        .bind(created_by.to_json())
        .bind(micros(dates.last_activity_at))
        .bind(micros(dates.retention_until))
        .bind(candidate.tax_id.as_ref().map(|tax_id| tax_id.kind.as_str()))
        .bind(
            candidate
                .tax_id
                .as_ref()
                .map(|tax_id| tax_id.digest.as_bytes()),
        )
        .bind(candidate.linkedin_url.as_deref())
        .bind(phone_digest.as_ref().map(Digest::as_bytes))
        .bind(candidate.postal_code.as_deref())
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    if let Some(digest) = &phone_digest {
        super::phone_state::gained(tx, unit, digest, now).await?;
    }
    Ok(get(tx, unit, id)
        .await?
        .expect("the candidate was just created"))
}

/// Replaces the job preferences of one candidate of `unit` that is not anonymized. The caller
/// validates them and holds the candidate's row lock.
pub async fn set_job_preferences(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: CandidateId,
    preferences: &JobPreferences,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    let pay = preferences.desired_pay.as_ref();
    sqlx::query(&tenant_sql(SET_JOB_PREFERENCES))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .bind(pay.map(|pay| pay.min_cents))
        .bind(pay.map(|pay| pay.currency.as_str()))
        .bind(pay.map(|pay| pay.period.as_str()))
        .bind(&preferences.contract_types)
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Which contact keys an [`update`] changed, for the audit trail and the portal credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContactChange {
    pub email: bool,
    pub phone: bool,
}

/// The other candidates of `unit` that hold a key of `keys` (one entry per key and holder), for
/// the `409 candidate-key-held` of ADR 0010 section 3. `except` is the candidate being updated.
/// The caller filters the list by what its viewer may see.
pub async fn conflicts(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    except: Option<CandidateId>,
    keys: KeySet<'_>,
) -> Result<Vec<KeyHolder>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(CONFLICTS))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(except.map(CandidateId::as_uuid))
        .bind(keys.email)
        .bind(keys.phone)
        .bind(
            keys.tax_id_digests
                .iter()
                .map(|digest| digest.as_bytes().to_vec())
                .collect::<Vec<_>>(),
        )
        .bind(keys.linkedin_url)
        .fetch_all(tx.conn())
        .await?;
    let mut holders = Vec::new();
    for row in rows {
        let candidate_id = CandidateId::from_uuid(row.try_get("id")?);
        for key in KeyKind::ALL {
            let held: Option<bool> = row.try_get(key.as_str())?;
            if held == Some(true) {
                holders.push(KeyHolder { key, candidate_id });
            }
        }
    }
    Ok(holders)
}

/// The keys one candidate typed, to find who else holds them.
pub struct HolderKeys<'a> {
    pub except: CandidateId,
    pub phone: Option<&'a str>,
    pub tax_id_digest: Option<Digest>,
    pub linkedin_url: Option<&'a str>,
}

/// [`conflicts`] of each of `sets`, in one statement: entry `n` answers set `n`.
pub async fn conflicts_of(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    sets: &[HolderKeys<'_>],
) -> Result<Vec<Vec<KeyHolder>>, DbError> {
    let mut holders: Vec<Vec<KeyHolder>> = sets.iter().map(|_| Vec::new()).collect();
    if sets.is_empty() {
        return Ok(holders);
    }
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(CONFLICTS_OF))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(
            sets.iter()
                .map(|set| set.except.as_uuid())
                .collect::<Vec<_>>(),
        )
        .bind(sets.iter().map(|set| set.phone).collect::<Vec<_>>())
        .bind(
            sets.iter()
                .map(|set| {
                    set.tax_id_digest
                        .as_ref()
                        .map(|digest| digest.as_bytes().to_vec())
                })
                .collect::<Vec<_>>(),
        )
        .bind(sets.iter().map(|set| set.linkedin_url).collect::<Vec<_>>())
        .fetch_all(tx.conn())
        .await?;
    for row in rows {
        let set = usize::try_from(row.try_get::<i64, _>("ordinal")? - 1)
            .ok()
            .and_then(|set| holders.get_mut(set))
            .ok_or_else(|| DbError::Query("a key holder answers no key set".into()))?;
        let candidate_id = CandidateId::from_uuid(row.try_get("id")?);
        for key in [KeyKind::Phone, KeyKind::TaxId, KeyKind::LinkedinUrl] {
            let held: Option<bool> = row.try_get(key.as_str())?;
            if held == Some(true) {
                set.push(KeyHolder { key, candidate_id });
            }
        }
    }
    Ok(holders)
}

/// Lookup by key (ADR 0010 section 8): the candidates of `unit`, not anonymized, that hold the key
/// `query` is, typed in full. The query is tried against each normalizer and matches through the
/// unique indexes: an exact value, never a prefix. `visible` says which keys the viewer sees
/// unmasked on a candidate of the unit; a key it does not see matches nothing, so a masked viewer
/// cannot find out who holds a number by typing it.
pub async fn lookup_by_key(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    query: &LookupQuery,
    visible: impl Fn(KeyKind) -> bool,
) -> Result<Vec<KeyHolder>, DbError> {
    let shown = |kind: KeyKind| visible(kind);
    let keys = KeySet {
        email: query.email.as_deref().filter(|_| shown(KeyKind::Email)),
        phone: query.phone.as_deref().filter(|_| shown(KeyKind::Phone)),
        tax_id_digests: if shown(KeyKind::TaxId) {
            &query.tax_id_digests
        } else {
            &[]
        },
        linkedin_url: query
            .linkedin_url
            .as_deref()
            .filter(|_| shown(KeyKind::LinkedinUrl)),
    };
    conflicts(tx, unit, None, keys).await
}

/// Replaces every editable field of one candidate of `unit` that is not anonymized, and sets its
/// last activity and retention date. A change of the email or the phone ends the candidate's
/// portal links and sessions that proved that key, under the same lock. Returns `None` when
/// there is no such candidate, and otherwise which contact keys changed.
pub async fn update(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    unit: BusinessUnitId,
    id: CandidateId,
    candidate: &ValidCandidate,
    now: Timestamp,
    retention_until: Timestamp,
) -> Result<Option<(Candidate, ContactChange)>, WriteError> {
    let dates = Dates {
        last_activity_at: now,
        retention_until,
    };
    update_dated(tx, keys, unit, id, candidate, Some(dates), now).await
}

/// [`update`], with the activity and the time of the write apart. `None` keeps the last activity
/// and the retention date. `at` is when the write happens: number marks, screening and offer
/// links take it, whatever the activity is.
pub async fn update_dated(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    unit: BusinessUnitId,
    id: CandidateId,
    candidate: &ValidCandidate,
    dates: Option<Dates>,
    at: Timestamp,
) -> Result<Option<(Candidate, ContactChange)>, WriteError> {
    let organization_id = tx.organization_id();
    // Read under the row lock, to tell whether this write changes what links are bound to.
    let Some(before) = get_for_update(tx, unit, id).await? else {
        return Ok(None);
    };
    let new_digest = phone_digest(keys, organization_id, candidate.phone.as_deref());
    let changed = sqlx::query(&tenant_sql(UPDATE))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .bind(&candidate.full_name)
        .bind(candidate.email.as_deref())
        .bind(candidate.phone.as_deref())
        .bind(candidate.country.map(CountryCode::as_str))
        .bind(candidate.locale.as_str())
        .bind(dates.map(|dates| micros(dates.last_activity_at)))
        .bind(dates.map(|dates| micros(dates.retention_until)))
        .bind(candidate.tax_id.as_ref().map(|tax_id| tax_id.kind.as_str()))
        .bind(
            candidate
                .tax_id
                .as_ref()
                .map(|tax_id| tax_id.digest.as_bytes()),
        )
        .bind(candidate.linkedin_url.as_deref())
        .bind(new_digest.as_ref().map(Digest::as_bytes))
        .bind(candidate.postal_code.as_deref())
        .fetch_optional(tx.conn())
        .await?;
    let Some(changed) = changed else {
        return Ok(None);
    };
    // Inputs of the talent profile (talent pool search spec §6.1).
    if changed.try_get("location_changed").map_err(DbError::from)? {
        crate::talent::enqueue_refresh(tx, unit, id).await?;
    }
    let change = ContactChange {
        email: changed.try_get("email_changed").map_err(DbError::from)?,
        phone: changed.try_get("phone_changed").map_err(DbError::from)?,
    };
    if change.phone {
        let old: Option<Vec<u8>> = changed.try_get("old_phone_digest").map_err(DbError::from)?;
        if let Some(old) = old.and_then(|bytes| Digest::from_bytes(&bytes)) {
            super::phone_state::lost(tx, unit, id, &old, at).await?;
        }
        if let Some(digest) = &new_digest {
            super::phone_state::gained(tx, unit, digest, at).await?;
        }
    }
    for (changed, kind) in [
        (change.email, ProofKind::Email),
        (change.phone, ProofKind::Phone),
    ] {
        if changed {
            super::portal::revoke_proof(tx, unit, id, kind).await?;
        }
    }
    if change.email && before.email.is_some() {
        crate::interviews::room::contact_corrected(tx, unit, id, at).await?;
    }
    // Scheduling links sent to a key that changed or was cleared end with this write
    // (interview scheduling spec §7.5). A key that is only added had no link sent to it.
    crate::scheduling::booking::links::end_links_of_keys(
        tx,
        unit,
        id,
        change.email && before.email.is_some(),
        change.phone && before.phone.is_some(),
        at,
    )
    .await?;
    // Screening sessions that ran on the old contact, and the grants they made (screening
    // spec §6.2). Here, so that no caller can change a contact and miss it.
    crate::messaging::operations::contact_corrected(tx, unit, id, change, candidate, at).await?;
    if change.email && before.email.is_some() {
        crate::assessments::privacy::email_corrected(tx, unit, id).await?;
    }
    let updated = get(tx, unit, id).await?;
    // Offer links and queued emails of the old contact end with this write (offers spec §7.6,
    // **A correction ends every link**). Here, for the same reason.
    if let Some(updated) = &updated
        && crate::offers::contact_binding(keys, organization_id, &before)
            != crate::offers::contact_binding(keys, organization_id, updated)
    {
        crate::offers::correct_links(tx, unit, id, at).await?;
    }
    Ok(updated.map(|candidate| (candidate, change)))
}

/// Recomputes the retention date of every candidate of `unit` that is not anonymized, after an
/// input that applies to all of them changed (the unit's country): `days(country)` is the
/// retention in days for a candidate of that country of residence. Returns how many changed.
///
/// Locks those candidates' rows first, so each is recomputed from its latest committed country
/// of residence: a candidate update that holds a row (and may move the candidate to another
/// country) commits before this reads it. The caller holds the unit's row, changed, so a
/// candidate insert, which reads the unit `FOR SHARE`, either committed before or waits.
pub async fn recompute_retention(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    days: impl Fn(Option<CountryCode>) -> u32,
) -> Result<u64, DbError> {
    let organization_id = tx.organization_id();
    let locked: Vec<Option<String>> = sqlx::query_scalar(&tenant_sql(COUNTRIES))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    let countries: std::collections::BTreeSet<Option<String>> = locked.into_iter().collect();
    let mut changed = 0;
    for code in countries {
        let country = code
            .as_deref()
            .map(|code| CountryCode::parse(code).ok_or_else(|| unknown("country_code")))
            .transpose()?;
        let days = i32::try_from(days(country)).unwrap_or(i32::MAX / 24);
        changed += sqlx::query(&tenant_sql(SET_RETENTION))
            .bind(organization_id.as_uuid())
            .bind(unit.as_uuid())
            .bind(code)
            .bind(days)
            .execute(tx.conn())
            .await?
            .rows_affected();
    }
    Ok(changed)
}

fn unknown(column: &'static str) -> DbError {
    DbError::Query(Box::new(UnknownValue(column)))
}

/// A stored value outside what this build understands: the schema and the code disagree.
#[derive(Debug, thiserror::Error)]
#[error("candidates.{0} holds a value this build does not know")]
struct UnknownValue(&'static str);

#[cfg(test)]
mod created_by_tests {
    use super::*;

    #[test]
    fn a_candidate_created_by_itself_reads_back_and_is_no_staff_principal() {
        let by = CreatedBy::Candidate(CandidateId::new());
        assert_eq!(CreatedBy::from_json(&by.to_json()), Some(by));
        assert_eq!(CreatedBy::staff_from_json(&by.to_json()), None);
    }
}
