//! The send of a queued confirmation email (career-site-and-fast-apply §7.6; ADR 0014 A1): one
//! durable claim per outbox row, then the submission, the mail row, and its link locked in that
//! order until the bounded provider call returns. Whatever the result, the payload is retired:
//! an uncertain attempt is never retried. Only an attempt that failed before that call, for no
//! single row's fault ([`DbError::is_no_single_rows_fault`]), releases its claim for a later
//! drain. A release that fails, and a claim whose commit reports an error, are kept in memory
//! and released by the next drain. A process
//! that dies between the claim and the release leaves the row claimed, and its email is not sent:
//! accepted, so that no durable mark is needed.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use jiff::Timestamp;
use sqlx::types::Json;
use sqlx::{PgPool, Row};
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::ai::Clock;
use crate::candidates::identity::DigestKeys;
use crate::country_packs::privacy::{NoticeLocale, Purpose};
use crate::db::DbError;
use crate::email::{EmailSender, OutboundEmail};
use crate::fast_apply::email::{self, ConfirmationEmail};
use crate::fast_apply::{PendingConsent, takes_applications};
use crate::ids::{ApplicationSubmissionId, BusinessUnitId, JobId, OrganizationId};
use crate::repo::{self, micros, tenant_sql};
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// Attempts one replica runs at once. Each holds one connection for up to the send deadline, so
/// the number stays far below the workers' task budget and deletion work keeps its own.
pub const MAIL_ATTEMPTS: usize = 2;

/// The attempts one [`ConfirmationMail::drain`] makes before it leaves the rest for the next.
const DRAIN_LIMIT: usize = 100;

/// The claims still to release that a replica remembers for its next drains. One past the
/// limit stays claimed.
const UNRELEASED_LIMIT: usize = 100;

const CLAIM: &str = "UPDATE confirmation_email_outbox
SET claimed_at = to_timestamp($1::float8 / 1000000)
WHERE id = (
    SELECT id FROM confirmation_email_outbox
    WHERE claimed_at IS NULL
    ORDER BY created_at, id
    LIMIT 1
    FOR UPDATE SKIP LOCKED)
RETURNING id, organization_id, business_unit_id, application_submission_id, portal_link_id";

const LOCK_SUBMISSION: &str = "SELECT reference, job_id, pending_consents
FROM application_submissions
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
  AND confirmed_at IS NULL
FOR UPDATE";

const LOCK_MAIL: &str = "SELECT recipient, locale, token_nonce FROM confirmation_email_outbox
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
  AND application_submission_id = $3 AND id = $4 AND portal_link_id = $5
  AND claimed_at IS NOT NULL
FOR UPDATE";

const LOCK_LINK: &str = "SELECT message_id,
    (extract(epoch FROM expires_at) * 1000000)::bigint AS expires_at
FROM portal_links
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
  AND application_submission_id = $3 AND id = $4 AND kind = 'application_confirmation'
  AND used_at IS NULL AND expires_at > to_timestamp($5::float8 / 1000000)
FOR UPDATE";

const NAMES: &str = "SELECT j.title, u.name AS unit_name, o.slug
FROM jobs j
JOIN business_units u ON u.organization_id = j.organization_id AND u.id = j.business_unit_id
JOIN organizations o ON o.id = j.organization_id
WHERE /*tenant*/j.organization_id = $1 AND j.business_unit_id = $2 AND j.id = $3";

/// The names of a talent pool email, which has no job.
const UNIT_NAMES: &str = "SELECT u.name AS unit_name, o.slug
FROM business_units u
JOIN organizations o ON o.id = u.organization_id
WHERE /*tenant*/u.organization_id = $1 AND u.id = $2";

const RELEASE: &str = "UPDATE confirmation_email_outbox SET claimed_at = NULL
WHERE /*tenant*/organization_id = $1 AND id = $2
  AND claimed_at = to_timestamp($3::float8 / 1000000)";

const RETIRE: &str = "DELETE FROM confirmation_email_outbox
WHERE /*tenant*/organization_id = $1 AND id = $2";

#[derive(Clone)]
struct Claimed {
    id: Uuid,
    organization: OrganizationId,
    business_unit_id: Uuid,
    submission_id: ApplicationSubmissionId,
    link_id: Uuid,
    claimed_at: Timestamp,
}

impl Claimed {
    /// Whether this is the same claim, not a later one of the same row.
    fn is(&self, other: &Self) -> bool {
        self.id == other.id && self.claimed_at == other.claimed_at
    }
}

/// What sends the confirmation emails of a replica.
#[derive(Clone)]
pub struct ConfirmationMail {
    pool: PgPool,
    keys: DigestKeys,
    sender: Arc<dyn EmailSender>,
    public_origin: String,
    clock: Arc<dyn Clock>,
    lock_timeout: Duration,
    send_deadline: Duration,
    attempts: Arc<Semaphore>,
    unreleased: Arc<Mutex<Vec<Claimed>>>,
}

impl ConfirmationMail {
    pub fn new(
        pool: PgPool,
        keys: DigestKeys,
        sender: Arc<dyn EmailSender>,
        public_origin: String,
        clock: Arc<dyn Clock>,
        lock_timeout: Duration,
        send_deadline: Duration,
    ) -> Self {
        Self {
            pool,
            keys,
            sender,
            public_origin,
            clock,
            lock_timeout,
            send_deadline,
            attempts: Arc::new(Semaphore::new(MAIL_ATTEMPTS)),
            unreleased: Arc::default(),
        }
    }

    /// The same sender on another pool; the admission stays shared.
    #[must_use]
    pub fn with_pool(mut self, pool: PgPool) -> Self {
        self.pool = pool;
        self
    }

    /// Sends the queued emails, oldest first. Returns at once, without a connection, when the
    /// replica already runs [`MAIL_ATTEMPTS`] drains. Returns how many rows it claimed.
    pub async fn drain(&self) -> Result<usize, DbError> {
        let Ok(_permit) = self.attempts.try_acquire() else {
            return Ok(0);
        };
        self.release_unreleased().await;
        let mut claimed = 0;
        while claimed < DRAIN_LIMIT {
            let Some(mail) = self.claim().await? else {
                break;
            };
            claimed += 1;
            self.attempt(&mail).await?;
        }
        Ok(claimed)
    }

    async fn claim(&self) -> Result<Option<Claimed>, DbError> {
        let mut tx = SystemTx::begin_read_committed(&self.pool).await?;
        let claimed_at = self.clock.now();
        let row = sqlx::query(CLAIM)
            .bind(micros(claimed_at))
            .fetch_optional(tx.conn())
            .await?;
        let claimed = row.map(|row| {
            Ok::<_, DbError>(Claimed {
                id: row.try_get("id")?,
                organization: OrganizationId::from_uuid(row.try_get("organization_id")?),
                business_unit_id: row.try_get("business_unit_id")?,
                submission_id: ApplicationSubmissionId::from_uuid(
                    row.try_get("application_submission_id")?,
                ),
                link_id: row.try_get("portal_link_id")?,
                claimed_at,
            })
        });
        let claimed = claimed.transpose()?;
        if let Err(error) = tx.commit().await {
            // The commit can have taken effect with its answer lost. A release of a claim that
            // was never committed changes nothing.
            if let Some(mail) = &claimed {
                self.release_later(mail);
            }
            return Err(error);
        }
        Ok(claimed)
    }

    async fn attempt(&self, mail: &Claimed) -> Result<(), DbError> {
        let mut dispatched = false;
        let result = self.dispatch(mail, &mut dispatched).await;
        if !dispatched
            && result.as_ref().is_err_and(DbError::is_no_single_rows_fault)
            && self.release(mail).await.is_err()
        {
            tracing::warn!(
                submission_id = %mail.submission_id.as_uuid(),
                "the claim on a confirmation email could not be released"
            );
            self.release_later(mail);
        }
        result
    }

    fn release_later(&self, mail: &Claimed) {
        let mut unreleased = self.unreleased();
        if unreleased.len() < UNRELEASED_LIMIT {
            unreleased.push(mail.clone());
        }
    }

    /// Releases the claims kept for later, and stops at the first that fails once more. A
    /// claim is forgotten only after its release, so a cancelled drain loses none.
    async fn release_unreleased(&self) {
        let pending = self.unreleased().clone();
        for mail in pending {
            if self.release(&mail).await.is_err() {
                // To the back, so that one claim cannot keep the others waiting.
                let mut unreleased = self.unreleased();
                if let Some(at) = unreleased.iter().position(|kept| kept.is(&mail)) {
                    let failed = unreleased.remove(at);
                    unreleased.push(failed);
                }
                break;
            }
            self.unreleased().retain(|kept| !kept.is(&mail));
        }
    }

    fn unreleased(&self) -> MutexGuard<'_, Vec<Claimed>> {
        self.unreleased
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Gives back the claim of an attempt that never reached the provider.
    async fn release(&self, mail: &Claimed) -> Result<(), DbError> {
        let scope = TenantScope::new(mail.organization);
        let mut tx = TenantTx::begin_guarded(&self.pool, &scope, self.lock_timeout).await?;
        sqlx::query(&tenant_sql(RELEASE))
            .bind(mail.organization.as_uuid())
            .bind(mail.id)
            .bind(micros(mail.claimed_at))
            .execute(tx.conn())
            .await?;
        tx.commit().await
    }

    /// The guarded attempt. `dispatched` is set before the provider is called: from then on
    /// the email may have been accepted.
    async fn dispatch(&self, mail: &Claimed, dispatched: &mut bool) -> Result<(), DbError> {
        let scope = TenantScope::new(mail.organization);
        let mut tx = TenantTx::begin_guarded(&self.pool, &scope, self.lock_timeout).await?;
        if let Some(message) = self.message(&mut tx, mail).await? {
            // Accepted, refused, or unknown: the one attempt is spent, and the address and the
            // provider's words stay out of the logs.
            *dispatched = true;
            let sent = tokio::time::timeout(self.send_deadline, self.sender.send(message)).await;
            if !matches!(sent, Ok(Ok(_))) {
                tracing::warn!(
                    submission_id = %mail.submission_id.as_uuid(),
                    "a confirmation email was not accepted"
                );
            }
        }
        sqlx::query(&tenant_sql(RETIRE))
            .bind(mail.organization.as_uuid())
            .bind(mail.id)
            .execute(tx.conn())
            .await?;
        tx.commit().await
    }

    /// Locks the submission, the mail row, and the link, and builds the message while all
    /// three are still eligible and the job takes applications (without a job, the unit is not
    /// archived).
    async fn message(
        &self,
        tx: &mut TenantTx,
        mail: &Claimed,
    ) -> Result<Option<OutboundEmail>, DbError> {
        let organization = mail.organization.as_uuid();
        let Some(submission) = sqlx::query(&tenant_sql(LOCK_SUBMISSION))
            .bind(organization)
            .bind(mail.business_unit_id)
            .bind(mail.submission_id.as_uuid())
            .fetch_optional(tx.conn())
            .await?
        else {
            return Ok(None);
        };
        let Some(queued) = sqlx::query(&tenant_sql(LOCK_MAIL))
            .bind(organization)
            .bind(mail.business_unit_id)
            .bind(mail.submission_id.as_uuid())
            .bind(mail.id)
            .bind(mail.link_id)
            .fetch_optional(tx.conn())
            .await?
        else {
            return Ok(None);
        };
        let now = self.clock.now();
        let Some(link) = sqlx::query(&tenant_sql(LOCK_LINK))
            .bind(organization)
            .bind(mail.business_unit_id)
            .bind(mail.submission_id.as_uuid())
            .bind(mail.link_id)
            .bind(micros(now))
            .fetch_optional(tx.conn())
            .await?
        else {
            return Ok(None);
        };
        let job: Option<Uuid> = submission.try_get("job_id")?;
        let unit = BusinessUnitId::from_uuid(mail.business_unit_id);
        let open = match job {
            Some(job) => takes_applications(tx, unit, JobId::from_uuid(job)).await?,
            None => !repo::business_units::is_archived(tx, unit).await?,
        };
        if !open {
            return Ok(None);
        }
        let names = match job {
            Some(job) => {
                sqlx::query(&tenant_sql(NAMES))
                    .bind(organization)
                    .bind(mail.business_unit_id)
                    .bind(job)
                    .fetch_one(tx.conn())
                    .await?
            }
            None => {
                sqlx::query(&tenant_sql(UNIT_NAMES))
                    .bind(organization)
                    .bind(mail.business_unit_id)
                    .fetch_one(tx.conn())
                    .await?
            }
        };
        let job_title = match job {
            Some(_) => Some(names.try_get::<String, _>("title")?),
            None => None,
        };

        let Json(consents): Json<Vec<PendingConsent>> = submission.try_get("pending_consents")?;
        let purposes: Vec<Purpose> = consents.iter().map(|consent| consent.purpose).collect();
        let reference: String = submission.try_get("reference")?;
        let locale: String = queued.try_get("locale")?;
        let locale = NoticeLocale::ALL
            .into_iter()
            .find(|known| known.as_str() == locale)
            .ok_or_else(|| DbError::Query("an outbox row holds an unknown locale".into()))?;
        let nonce: Vec<u8> = queued.try_get("token_nonce")?;
        let token = self
            .keys
            .confirmation_token(mail.organization, mail.link_id, &nonce);
        let expires_at = Timestamp::from_microsecond(link.try_get("expires_at")?)
            .map_err(|_| DbError::Query("a link expiry is out of range".into()))?;
        let recipient: String = queued.try_get("recipient")?;
        let shown_reference = reference
            .split_at_checked(4)
            .map(|(first, last)| format!("{first}-{last}"))
            .unwrap_or(reference);
        let built = email::build(&ConfirmationEmail {
            submission_id: mail.submission_id,
            to: &recipient,
            locale,
            job_title: job_title.as_deref(),
            unit_name: &names.try_get::<String, _>("unit_name")?,
            reference: &shown_reference,
            purposes: &purposes,
            public_origin: &self.public_origin,
            organization_slug: &names.try_get::<String, _>("slug")?,
            token: &token,
            expires_at,
            message_id: &link.try_get::<String, _>("message_id")?,
        });
        // A message that cannot be built is retired like a refused one.
        Ok(built.ok())
    }
}
