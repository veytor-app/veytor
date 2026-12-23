//! The queued confirmation email of an email submission (career-site-and-fast-apply §7.6, step
//! 4.4; ADR 0014 A1): the two allowances, the link bound to the submission, and the outbox row
//! that a worker sends. No token is stored.

use argon2::password_hash::rand_core::{OsRng, RngCore};
use jiff::Timestamp;
use uuid::Uuid;

use crate::ai::clock;
use crate::candidates::identity::DigestKeys;
use crate::country_packs::privacy::NoticeLocale;
use crate::db::DbError;
use crate::ids::{ApplicationSubmissionId, BusinessUnitId};
use crate::portal;
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::repo::{audit_logs, micros, record_query, tenant_sql};
use crate::tenancy::TenantTx;

/// Confirmation emails per (unit, email) in one UTC day (A9).
pub const EMAILS_PER_ADDRESS: i32 = 3;

const TAKE_ADDRESS: &str = "INSERT INTO confirmation_email_windows AS w
    (organization_id, business_unit_id, contact_key_digest, day, sent)
VALUES ($1, $2, $3, (to_timestamp($4::float8 / 1000000) AT TIME ZONE 'UTC')::date, 1)
ON CONFLICT (organization_id, business_unit_id, contact_key_digest, day) DO UPDATE
    SET sent = w.sent + 1
    WHERE /*tenant*/w.organization_id = $1 AND w.sent < $5
RETURNING w.sent";

const TAKE_ORGANIZATION: &str = "INSERT INTO confirmation_email_days AS d
    (organization_id, day, sent)
VALUES ($1, (to_timestamp($2::float8 / 1000000) AT TIME ZONE 'UTC')::date, 1)
ON CONFLICT (organization_id, day) DO UPDATE
    SET sent = d.sent + 1
    WHERE /*tenant*/d.organization_id = $1 AND d.sent < (
        SELECT confirmation_email_daily_ceiling FROM organizations WHERE id = $1)
RETURNING d.sent";

const MARK_REACHED: &str = "UPDATE confirmation_email_days
SET reached_at = to_timestamp($2::float8 / 1000000)
WHERE /*tenant*/organization_id = $1
  AND day = (to_timestamp($2::float8 / 1000000) AT TIME ZONE 'UTC')::date
  AND reached_at IS NULL";

const INSERT_LINK: &str = "INSERT INTO portal_links
    (id, organization_id, business_unit_id, kind, application_submission_id, token_sha256,
     message_id, created_at, expires_at, proof_kind, proof_key_digest)
VALUES ($2, $1, $3, 'application_confirmation', $4, $5, $6,
    to_timestamp($7::float8 / 1000000), to_timestamp($8::float8 / 1000000), 'email', $9)";

const INSERT_EMAIL: &str = "INSERT INTO confirmation_email_outbox
    (id, organization_id, business_unit_id, application_submission_id, portal_link_id,
     recipient, locale, token_nonce, created_at)
VALUES ($2, $1, $3, $4, $5, $6, $7, $8, to_timestamp($9::float8 / 1000000))";

/// The submission to email. `recipient` is personal data.
pub(crate) struct QueuedConfirmation<'a> {
    pub submission_id: ApplicationSubmissionId,
    pub business_unit_id: BusinessUnitId,
    pub recipient: &'a str,
    pub contact_key_digest: &'a [u8; 32],
    pub locale: NoticeLocale,
    pub public_origin: &'a str,
}

/// Queues the email, or nothing when either allowance is spent. The caller answers the same
/// either way.
pub(crate) async fn enqueue(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    email: &QueuedConfirmation<'_>,
    now: Timestamp,
) -> Result<(), DbError> {
    let organization = tx.organization_id();
    // A refusal at the ceiling gives the address its place back.
    sqlx::query("SAVEPOINT confirmation_allowance")
        .execute(tx.conn())
        .await?;
    let address: Option<i32> = sqlx::query_scalar(&tenant_sql(TAKE_ADDRESS))
        .bind(organization.as_uuid())
        .bind(email.business_unit_id.as_uuid())
        .bind(&email.contact_key_digest[..])
        .bind(micros(now))
        .bind(EMAILS_PER_ADDRESS)
        .fetch_optional(tx.conn())
        .await?;
    if address.is_none() {
        return Ok(());
    }
    let within: Option<i32> = sqlx::query_scalar(&tenant_sql(TAKE_ORGANIZATION))
        .bind(organization.as_uuid())
        .bind(micros(now))
        .fetch_optional(tx.conn())
        .await?;
    if within.is_none() {
        sqlx::query("ROLLBACK TO SAVEPOINT confirmation_allowance")
            .execute(tx.conn())
            .await?;
        return ceiling_reached(tx, now).await;
    }

    let link_id = Uuid::new_v4();
    let mut nonce = [0; 16];
    OsRng.fill_bytes(&mut nonce);
    let token = keys.confirmation_token(organization, link_id, &nonce);
    let message_id = portal::new_message_id(&portal::message_domain(email.public_origin));
    let expires_at = clock::add(now, portal::LINK_VALIDITY);
    record_query(INSERT_LINK);
    sqlx::query(INSERT_LINK)
        .bind(organization.as_uuid())
        .bind(link_id)
        .bind(email.business_unit_id.as_uuid())
        .bind(email.submission_id.as_uuid())
        .bind(&token.hash()[..])
        .bind(&message_id)
        .bind(micros(now))
        .bind(micros(expires_at))
        .bind(&email.contact_key_digest[..])
        .execute(tx.conn())
        .await?;
    record_query(INSERT_EMAIL);
    sqlx::query(INSERT_EMAIL)
        .bind(organization.as_uuid())
        .bind(Uuid::new_v4())
        .bind(email.business_unit_id.as_uuid())
        .bind(email.submission_id.as_uuid())
        .bind(link_id)
        .bind(email.recipient)
        .bind(email.locale.as_str())
        .bind(&nonce[..])
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// The first refusal of the day is recorded and audited.
async fn ceiling_reached(tx: &mut TenantTx, now: Timestamp) -> Result<(), DbError> {
    let organization = tx.organization_id();
    let first = sqlx::query(&tenant_sql(MARK_REACHED))
        .bind(organization.as_uuid())
        .bind(micros(now))
        .execute(tx.conn())
        .await?
        .rows_affected()
        == 1;
    if first {
        let entry = NewAuditEntry {
            business_unit_id: None,
            actor: Actor::System,
            subject: Subject::Organization(organization),
            event: AuditEvent::ConfirmationEmailCeilingReached,
            trace_id: None,
            occurred_at: now,
        };
        audit_logs::append(tx, &entry).await?;
    }
    Ok(())
}
