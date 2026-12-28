//! The one-time code of a phone submission (career-site-and-fast-apply §7.6, **Confirmation
//! code**; ADR 0010 §5): "Send a new code", and the submission's unit and number as delivery
//! reads them.

use jiff::{SignedDuration, Timestamp};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::auth::link_token::LinkToken;
use crate::candidates::identity::Digest;
use crate::country_packs::privacy::NoticeLocale;
use crate::db::DbError;
use crate::email::BoxFuture;
use crate::fast_apply::takes_applications;
use crate::identity::challenge::{self, SubmissionCode};
use crate::identity::delivery::{SubmissionContact, SubmissionDirectory};
use crate::ids::{BusinessUnitId, JobId, OrganizationId};
use crate::repo::{micros, record_query, tenant_sql};
use crate::storage::sha256_hex;
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// How long an unconfirmed submission can be confirmed.
pub const CONFIRMABLE_FOR: SignedDuration = SignedDuration::from_hours(48);

const LOCK_BY_TOKEN: &str = "SELECT id, business_unit_id, job_id, contact_key_digest,
    privacy_notice ->> 'locale' AS locale
FROM application_submissions
WHERE /*tenant*/organization_id = $1 AND confirmation_token_sha256 = $2
  AND contact_key_kind = 'phone' AND confirmed_at IS NULL
  AND created_at > to_timestamp($3::float8 / 1000000)
FOR UPDATE";

const CONTACT: &str = "SELECT organization_id, business_unit_id, job_id,
    submitted_contact ->> 'phone' AS phone
FROM application_submissions WHERE id = $1 AND confirmed_at IS NULL";

/// What `application_submissions.confirmation_token_sha256` holds for `token`.
pub fn confirmation_token_hash(token: &str) -> String {
    sha256_hex(token.as_bytes())
}

/// The answer to "Send a new code": a token of the same form whether or not it names a row.
#[derive(Debug)]
pub struct Requested {
    token: LinkToken,
    challenge_id: Option<Uuid>,
}

impl Requested {
    pub fn token(&self) -> &LinkToken {
        &self.token
    }

    /// The stored challenge whose code is to be sent.
    pub fn challenge_id(&self) -> Option<Uuid> {
        self.challenge_id
    }
}

/// Requests a new code for the unconfirmed phone submission `confirmation_token` belongs to. An
/// unknown token, a confirmed or expired submission, one whose job takes no applications, and a
/// spent limit store nothing.
pub async fn resend(
    pool: &PgPool,
    organization: OrganizationId,
    confirmation_token: &str,
    now: Timestamp,
) -> Result<Requested, DbError> {
    let token = LinkToken::generate();
    let scope = TenantScope::new(organization);
    let mut tx = TenantTx::begin_read_committed(pool, &scope).await?;
    let oldest = now.checked_sub(CONFIRMABLE_FOR).unwrap_or(Timestamp::MIN);
    record_query(LOCK_BY_TOKEN);
    let submission = sqlx::query(&tenant_sql(LOCK_BY_TOKEN))
        .bind(organization.as_uuid())
        .bind(confirmation_token_hash(confirmation_token))
        .bind(micros(oldest))
        .fetch_optional(tx.conn())
        .await?;
    let open = match &submission {
        Some(row) => {
            let unit = BusinessUnitId::from_uuid(row.try_get("business_unit_id")?);
            // A talent pool submission takes no code: it answers as an unknown token does.
            match row.try_get::<Option<Uuid>, _>("job_id")? {
                Some(job) => takes_applications(&mut tx, unit, JobId::from_uuid(job)).await?,
                None => false,
            }
        }
        None => false,
    };
    let challenge_id = match submission.filter(|_| open) {
        Some(row) => {
            let digest = Digest::from_bytes(&row.try_get::<Vec<u8>, _>("contact_key_digest")?)
                .ok_or_else(|| DbError::Query("a contact key digest is not 32 bytes".into()))?;
            let locale = row.try_get::<String, _>("locale")?;
            let request = SubmissionCode {
                organization,
                digest: &digest,
                submission_id: row.try_get("id")?,
                token: &token,
                locale: NoticeLocale::parse(&locale).unwrap_or(NoticeLocale::EnUs),
                now,
            };
            challenge::issue_submission_confirm(tx.conn(), &request).await?
        }
        None => None,
    };
    tx.commit().await?;
    Ok(Requested {
        token,
        challenge_id,
    })
}

/// The submissions a `submission_confirm` code is delivered for.
#[derive(Debug, Clone)]
pub struct SubmissionContacts {
    pool: PgPool,
}

impl SubmissionContacts {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

impl SubmissionDirectory for SubmissionContacts {
    fn contact<'a>(
        &'a self,
        submission_id: Uuid,
    ) -> BoxFuture<'a, Result<Option<SubmissionContact>, DbError>> {
        Box::pin(async move {
            let mut tx = SystemTx::begin_read_committed(&self.pool).await?;
            let row = sqlx::query(CONTACT)
                .bind(submission_id)
                .fetch_optional(tx.conn())
                .await?;
            tx.rollback().await?;
            let Some(row) = row else {
                return Ok(None);
            };
            let organization = OrganizationId::from_uuid(row.try_get("organization_id")?);
            let business_unit_id = BusinessUnitId::from_uuid(row.try_get("business_unit_id")?);
            let Some(job) = row.try_get::<Option<Uuid>, _>("job_id")? else {
                return Ok(None);
            };
            let job = JobId::from_uuid(job);
            let scope = TenantScope::new(organization);
            let mut tx = TenantTx::begin_read_committed(&self.pool, &scope).await?;
            let open = takes_applications(&mut tx, business_unit_id, job).await?;
            tx.rollback().await?;
            if !open {
                return Ok(None);
            }
            Ok(Some(SubmissionContact {
                business_unit_id,
                phone: row.try_get("phone")?,
            }))
        })
    }
}
