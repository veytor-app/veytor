//! Delivery of one `offer_emails` row (offers spec §7.8), with the claim, send, and fenced result
//! write of ADR 0008 §2: a guarded transaction takes the candidate `FOR SHARE`, applies the
//! guards, claims the row and counts the attempt; the send happens after it commits with no lock
//! held; a second transaction writes the result only while the claim is still this delivery's.
//!
//! The link is derived here from the row's `link_version`, into what is sent. It is never
//! stored and never logged.

use std::sync::Arc;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use sqlx::PgPool;
use subtle::ConstantTimeEq as _;
use uuid::Uuid;

use crate::ai::Clock;
use crate::auth::UserStatus;
use crate::auth::permissions::{OrgPermission, Permissions, UnitPermission};
use crate::candidates::identity::DigestKeys;
use crate::country_packs::NoticeLocale;
use crate::db::DbError;
use crate::email::{EmailError, EmailSender, IdempotencyKey, Mailbox, OutboundEmail};
use crate::ids::{
    BusinessUnitId, CandidateId, JobId, JobOfferId, OfferEmailId, OrganizationId, UserId,
};
use crate::jobs::JobLanguage;
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::queue::OfferEmailInput;
use crate::repo::{self, tenant_sql};
use crate::tenancy::{TenantScope, TenantTx};

use super::dispatch::{EmailKind, EmailRecipient, SkipReason};
use super::links::{OfferLink, OfferLinkKey};
use super::repository::{self, Row};
use super::{OfferStatus, contact_binding};

/// The sends one row gets.
const MAX_ATTEMPTS: i32 = 5;
/// How long a claim lasts.
const CLAIM: Duration = Duration::from_secs(45);
/// How long one send may take, inside its claim.
const SEND_DEADLINE: Duration = Duration::from_secs(15);

/// Which offer a row is about, read without a lock: all three are immutable.
const SUBJECT: &str = "\
SELECT e.business_unit_id, e.offer_id, o.candidate_id
FROM offer_emails e
JOIN job_offers o ON o.organization_id = e.organization_id AND o.id = e.offer_id
WHERE /*tenant*/e.organization_id = $1 AND e.id = $2";

const LOCK_ROW: &str = "\
SELECT kind, recipient, link_version, recipient_email_sha256, status, attempts,
       COALESCE(claimed_until > now(), false) AS claim_is_live
FROM offer_emails
WHERE /*tenant*/organization_id = $1 AND id = $2
FOR UPDATE SKIP LOCKED";

const CLAIM_ROW: &str = "\
UPDATE offer_emails
SET status = 'sending', claim_token = $3,
    claimed_until = clock_timestamp() + $4::float8 * interval '1 second', attempts = attempts + 1
WHERE /*tenant*/organization_id = $1 AND id = $2
RETURNING extract(epoch FROM (claimed_until - clock_timestamp()))::float8";

const SKIP: &str = "\
UPDATE offer_emails
SET status = 'skipped', skip_reason = $3, claimed_until = NULL, claim_token = NULL,
    completed_at = now()
WHERE /*tenant*/organization_id = $1 AND id = $2";

const EXHAUST: &str = "\
UPDATE offer_emails
SET status = 'failed', claimed_until = NULL, claim_token = NULL, completed_at = now()
WHERE /*tenant*/organization_id = $1 AND id = $2";

/// The fenced result write: only the claim that sent may record.
const RECORD: &str = "\
UPDATE offer_emails
SET status = $4, message_id = $5, claimed_until = NULL, claim_token = NULL,
    completed_at = CASE WHEN $4 = 'pending' THEN NULL ELSE now() END
WHERE /*tenant*/organization_id = $1 AND id = $2 AND claim_token = $3 AND status = 'sending'";

/// What a delivery needs besides the database.
#[derive(Clone)]
pub struct Settings {
    pub sender: Arc<dyn EmailSender>,
    /// The origin of the links.
    pub public_origin: String,
    pub link_key: OfferLinkKey,
    pub digest_keys: DigestKeys,
    pub lock_timeout: Duration,
    /// Measures how much of a claim is left when the send starts.
    pub monotonic: Arc<dyn Fn() -> Instant + Send + Sync>,
    /// The application clock, which decides an offer's expiry.
    pub clock: Arc<dyn Clock>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Sent,
    /// The email must not go, and is marked so.
    Skipped,
    /// The row ended `failed`.
    Failed,
    /// Still deliverable: try again later.
    Retry,
    /// Another delivery holds it.
    Busy,
    /// Nothing to do.
    Nothing,
}

#[derive(sqlx::FromRow)]
struct SubjectRow {
    business_unit_id: Uuid,
    offer_id: Uuid,
    candidate_id: Uuid,
}

#[derive(sqlx::FromRow)]
struct EmailRow {
    kind: String,
    recipient: sqlx::types::Json<EmailRecipient>,
    link_version: Option<i32>,
    recipient_email_sha256: Option<String>,
    status: String,
    attempts: i32,
    claim_is_live: bool,
}

struct Claimed {
    token: Uuid,
    unit: BusinessUnitId,
    offer: JobOfferId,
    candidate: CandidateId,
    kind: EmailKind,
    attempts: i32,
    message: OutboundEmail,
    message_id: String,
    /// The monotonic time just before the claim statement, and what the claim had left then.
    claimed_at: Instant,
    budget: Duration,
}

enum Guarded {
    Send(Box<Claimed>),
    Done(Outcome),
}

/// Delivers the email of `input`, once at most per call.
pub async fn deliver(
    pool: &PgPool,
    settings: &Settings,
    input: OfferEmailInput,
) -> Result<Outcome, DbError> {
    let scope = TenantScope::new(OrganizationId::from_uuid(input.organization_id));
    let id = OfferEmailId::from_uuid(input.email_id);
    let mut tx = TenantTx::begin_guarded(pool, &scope, settings.lock_timeout).await?;
    let guarded = claim(&mut tx, settings, id).await?;
    tx.commit().await?;
    let claimed = match guarded {
        Guarded::Send(claimed) => claimed,
        Guarded::Done(outcome) => return Ok(outcome),
    };
    // A send that could outlive the claim would let a second delivery send beside it. The row
    // stays `sending`, and a delivery after the claim takes it.
    let elapsed = (settings.monotonic)().saturating_duration_since(claimed.claimed_at);
    if elapsed.saturating_add(SEND_DEADLINE) >= claimed.budget {
        return Ok(Outcome::Retry);
    }

    let sent = tokio::time::timeout(SEND_DEADLINE, settings.sender.send(claimed.message.clone()))
        .await
        .unwrap_or(Err(EmailError::Unavailable));
    let (status, outcome) = match &sent {
        Ok(_) => ("sent", Outcome::Sent),
        Err(EmailError::Rejected { permanent: true } | EmailError::InvalidAddress) => {
            ("failed", Outcome::Failed)
        }
        Err(_) if claimed.attempts >= MAX_ATTEMPTS => ("failed", Outcome::Failed),
        Err(_) => ("pending", Outcome::Retry),
    };

    // The audit row of a send is written first, so it holds even when the fenced write does not.
    if sent.is_ok() {
        let mut tx = TenantTx::begin_guarded(pool, &scope, settings.lock_timeout).await?;
        audit_sent(&mut tx, &claimed, id).await?;
        tx.commit().await?;
    }
    let mut tx = TenantTx::begin_guarded(pool, &scope, settings.lock_timeout).await?;
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(RECORD))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(claimed.token)
        .bind(status)
        .bind(sent.is_ok().then_some(claimed.message_id.as_str()))
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    Ok(outcome)
}

async fn audit_sent(tx: &mut TenantTx, claimed: &Claimed, id: OfferEmailId) -> Result<(), DbError> {
    let entry = NewAuditEntry {
        business_unit_id: Some(claimed.unit),
        actor: Actor::System,
        subject: Subject::Candidate(claimed.candidate),
        event: AuditEvent::OfferEmailSent {
            offer_id: claimed.offer,
            email_id: id,
            kind: claimed.kind.as_str(),
        },
        trace_id: None,
        occurred_at: repo::messaging_sessions::database_now(tx).await?,
    };
    repo::audit_logs::append(tx, &entry).await?;
    Ok(())
}

async fn skip(tx: &mut TenantTx, id: OfferEmailId, reason: SkipReason) -> Result<Guarded, DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(SKIP))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(reason.as_str())
        .execute(tx.conn())
        .await?;
    Ok(Guarded::Done(Outcome::Skipped))
}

/// Ends the row `failed`: it will never be sent.
async fn fail(tx: &mut TenantTx, id: OfferEmailId) -> Result<Guarded, DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(EXHAUST))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(Guarded::Done(Outcome::Failed))
}

fn invalid(what: &'static str) -> DbError {
    DbError::Query(format!("an offer email delivery found no {what}").into())
}

async fn claim(
    tx: &mut TenantTx,
    settings: &Settings,
    id: OfferEmailId,
) -> Result<Guarded, DbError> {
    let done = |outcome| Ok(Guarded::Done(outcome));
    let organization_id = tx.organization_id();
    let subject: Option<SubjectRow> = sqlx::query_as(&tenant_sql(SUBJECT))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    let Some(subject) = subject else {
        return done(Outcome::Nothing);
    };
    let unit = BusinessUnitId::from_uuid(subject.business_unit_id);
    let offer_id = JobOfferId::from_uuid(subject.offer_id);
    let candidate_id = CandidateId::from_uuid(subject.candidate_id);
    let candidate = repo::candidates::get_for_share(tx, unit, candidate_id)
        .await?
        .ok_or_else(|| invalid("candidate"))?;
    let row: Option<EmailRow> = sqlx::query_as(&tenant_sql(LOCK_ROW))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    let Some(row) = row else {
        return done(Outcome::Busy);
    };
    match row.status.as_str() {
        "pending" => {}
        "sending" if row.claim_is_live => return done(Outcome::Busy),
        "sending" => {}
        _ => return done(Outcome::Nothing),
    }
    let kind = EmailKind::parse(&row.kind).ok_or_else(|| invalid("known kind"))?;
    let offer = repository::get(tx, unit, offer_id, false)
        .await?
        .ok_or_else(|| invalid("offer"))?;
    if candidate.is_anonymized() {
        return skip(tx, id, SkipReason::CandidateErased).await;
    }

    let to = match row.recipient.0 {
        EmailRecipient::Candidate {} => {
            if offer.status()? == OfferStatus::Withdrawn {
                return skip(tx, id, SkipReason::OfferWithdrawn).await;
            }
            if row.link_version != Some(offer.link_version) {
                return skip(tx, id, SkipReason::LinkSuperseded).await;
            }
            let Some(email) = candidate.email.clone() else {
                return skip(tx, id, SkipReason::NoEmail).await;
            };
            let binding = contact_binding(&settings.digest_keys, organization_id, &candidate);
            let bound = row
                .recipient_email_sha256
                .as_deref()
                .is_some_and(|digest| bool::from(digest.as_bytes().ct_eq(binding.as_bytes())));
            if !bound {
                return skip(tx, id, SkipReason::RecipientChanged).await;
            }
            // Read after the last lock, as the offer page does, and inclusive like it.
            if kind == EmailKind::OfferSent
                && offer.status()? == OfferStatus::SentToCandidate
                && offer
                    .expires_at
                    .is_some_and(|at| settings.clock.now() >= repo::from_micros(at))
            {
                return fail(tx, id).await;
            }
            To {
                address: email,
                user: None,
            }
        }
        EmailRecipient::User { id: user_id } => {
            let to = match user_to(tx, unit, user_id, kind).await? {
                Ok(to) => to,
                Err(reason) => return skip(tx, id, reason).await,
            };
            // A request whose offer was recalled or decided since asks for nothing.
            if kind == EmailKind::ApprovalRequest
                && !repository::approval_awaited(tx, id, user_id).await?
            {
                return skip(tx, id, SkipReason::RecipientNoAccess).await;
            }
            to
        }
    };
    if row.attempts >= MAX_ATTEMPTS {
        return fail(tx, id).await;
    }

    // A receipt links to the signed text, so that text must still read back as signed.
    if kind == EmailKind::OfferAcceptedReceipt
        && super::access::signed_disclosure(tx, &offer)
            .await?
            .is_none()
    {
        tracing::error!(offer_id = %offer.id, "a signed disclosure does not read back");
        return fail(tx, id).await;
    }

    let message_id =
        crate::portal::new_message_id(&crate::portal::message_domain(&settings.public_origin));
    let about = About {
        unit,
        offer: &offer,
        kind,
        candidate_name: candidate.full_name.as_deref(),
        candidate_locale: candidate.locale,
    };
    let (subject_line, body) = render(tx, settings, &about).await?;
    let mailbox = match &to.user {
        Some(name) => Mailbox::with_name(to.address.as_str(), name),
        None => Mailbox::new(to.address.as_str()),
    };
    let key = IdempotencyKey::new(&format!("offer_email.{}", id.as_uuid()));
    let message = mailbox.and_then(|mailbox| {
        OutboundEmail::new(vec![mailbox], subject_line, body, key?)?.with_message_id(&message_id)
    });
    // An address or header the sender would refuse never becomes sendable.
    let Ok(message) = message else {
        return fail(tx, id).await;
    };
    let token = Uuid::new_v4();
    // Measured from before the claim statement, so the commit's latency counts.
    let claimed_at = (settings.monotonic)();
    let remaining: f64 = sqlx::query_scalar(&tenant_sql(CLAIM_ROW))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(token)
        .bind(CLAIM.as_secs_f64())
        .fetch_one(tx.conn())
        .await?;
    Ok(Guarded::Send(Box::new(Claimed {
        token,
        unit,
        offer: offer_id,
        candidate: candidate_id,
        kind,
        attempts: row.attempts + 1,
        message,
        message_id,
        claimed_at,
        budget: Duration::from_secs_f64(remaining.max(0.0)),
    })))
}

/// An address to send to. Personal data.
struct To {
    address: String,
    /// A user's display name; a candidate is addressed by the address alone.
    user: Option<String>,
}

/// A user, who must still be active and hold, in the offer's unit now, what the email shows.
async fn user_to(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: UserId,
    kind: EmailKind,
) -> Result<Result<To, SkipReason>, DbError> {
    let Some(user) = repo::users::get(tx, id).await? else {
        return Ok(Err(SkipReason::RecipientInactive));
    };
    if user.status != UserStatus::Active {
        return Ok(Err(SkipReason::RecipientInactive));
    }
    let memberships = repo::memberships::for_user(tx, id).await?;
    let permissions = Permissions::for_user(user.org_role, &memberships);
    let about_offers = if kind == EmailKind::ApprovalRequest {
        UnitPermission::OffersApprove
    } else {
        UnitPermission::OffersRead
    };
    // An archived unit's offers are shown only to who manages units (ADR 0003 §1).
    let archived = repo::business_units::get(tx, unit)
        .await?
        .ok_or_else(|| invalid("unit"))?
        .is_archived();
    let holds = [about_offers, UnitPermission::CandidatesPiiRead]
        .into_iter()
        .all(|permission| permissions.require_in(unit, permission).is_ok())
        && (!archived
            || permissions
                .require(OrgPermission::BusinessUnitsManage)
                .is_ok());
    Ok(if holds {
        Ok(To {
            address: user.email,
            user: Some(user.display_name),
        })
    } else {
        Err(SkipReason::RecipientNoAccess)
    })
}

struct About<'a> {
    unit: BusinessUnitId,
    offer: &'a Row,
    kind: EmailKind,
    candidate_name: Option<&'a str>,
    candidate_locale: NoticeLocale,
}

/// The subject and body, in the candidate's language for the candidate and the job's for a user.
async fn render(
    tx: &mut TenantTx,
    settings: &Settings,
    about: &About<'_>,
) -> Result<(String, String), DbError> {
    let job = repo::jobs::get(tx, about.unit, JobId::from_uuid(about.offer.job_id))
        .await?
        .ok_or_else(|| invalid("job"))?;
    let organization = repo::organizations::current(tx)
        .await?
        .ok_or_else(|| invalid("organization"))?;
    let origin = settings.public_origin.trim_end_matches('/');
    let offer_id = JobOfferId::from_uuid(about.offer.id);
    let job_locale = match job.content.language {
        JobLanguage::EnUs => NoticeLocale::EnUs,
        JobLanguage::PtBr => NoticeLocale::PtBr,
    };
    macro_rules! template {
        ($locale:expr, $name:literal) => {
            match $locale {
                NoticeLocale::EnUs => include_str!(concat!(
                    "../country_packs/generic/emails/",
                    $name,
                    ".en-US.txt"
                )),
                NoticeLocale::PtBr => include_str!(concat!(
                    "../country_packs/generic/emails/",
                    $name,
                    ".pt-BR.txt"
                )),
            }
        };
    }
    let candidate_link = || {
        let token = OfferLink {
            offer_id,
            link_version: about.offer.link_version,
        }
        .token(&settings.link_key);
        format!("{origin}/offer/open#token={token}")
    };
    let staff_link = format!("{origin}/offers?offer={}", offer_id.as_uuid());
    let mut reason = String::new();
    let (template, link) = match about.kind {
        EmailKind::OfferSent => (
            template!(about.candidate_locale, "offer_sent"),
            candidate_link(),
        ),
        EmailKind::OfferAcceptedReceipt => (
            template!(about.candidate_locale, "offer_accepted_receipt"),
            candidate_link(),
        ),
        EmailKind::ApprovalRequest => (template!(job_locale, "offer_approval_request"), staff_link),
        // The reason is its code, never the candidate's note.
        EmailKind::OfferAnswered => {
            let answer = repository::answers(tx, &[about.offer.id])
                .await?
                .pop()
                .ok_or_else(|| invalid("answer"))?;
            reason = answer.decline_reason.unwrap_or_default();
            let template = if answer.status == OfferStatus::Declined.as_str() {
                template!(job_locale, "offer_answered_declined")
            } else {
                template!(job_locale, "offer_answered_accepted")
            };
            (template, staff_link)
        }
        // Their rows come with the slices that write them.
        _ => return Err(invalid("template for this kind")),
    };
    let (subject, body) = template
        .split_once("\n---\n")
        .ok_or_else(|| invalid("template separator"))?;
    let expires = about
        .offer
        .expires_at
        .and_then(|at| Timestamp::from_microsecond(at).ok())
        .map(|at| at.strftime("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_default();
    let revision = about.offer.revision.to_string();
    let values = [
        ("{organization_name}", organization.name.as_str()),
        ("{job_title}", job.content.title.as_str()),
        ("{expires}", expires.as_str()),
        ("{revision}", revision.as_str()),
        ("{candidate_name}", about.candidate_name.unwrap_or_default()),
        ("{link}", link.as_str()),
        ("{reason}", reason.as_str()),
    ];
    Ok((
        fill(subject.trim(), &values),
        fill(body.trim_start_matches('\n'), &values),
    ))
}

/// Fills every placeholder in one pass, so no value can bring in another.
fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        match values
            .iter()
            .find_map(|(name, value)| Some((rest.strip_prefix(name)?, value)))
        {
            Some((after, value)) => {
                out.push_str(value);
                rest = after;
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::fill;

    #[test]
    fn a_value_brings_in_no_placeholder() {
        let values = [("{job_title}", "{link}"), ("{link}", "https://x")];
        assert_eq!(fill("{job_title} {link} {", &values), "{link} https://x {");
    }
}
