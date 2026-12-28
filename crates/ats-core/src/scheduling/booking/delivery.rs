//! Delivery of a link's invitation (interview scheduling spec §7.4), with the guard, claim, send,
//! and fenced result write of ADR 0008 §2: a guarded transaction takes the candidate `FOR SHARE`
//! and the link, reads the address and the link version together, claims the row and counts the
//! attempt. As ADR 0023 A6 asks, a second read, in its own short transaction immediately before the
//! send, sends nothing when the claim or the link changed since. The send happens with no lock
//! held, and a last transaction writes the result only while the claim is still this delivery's.
//!
//! The link is derived here into what is sent. It is never stored and never logged.

use std::sync::Arc;
use std::time::{Duration, Instant};

use sqlx::{PgPool, Row as _};
use uuid::Uuid;

use super::link::{LinkToken, SchedulingLinkKey};
use crate::country_packs::{CountryCode, NoticeLocale};
use crate::db::DbError;
use crate::email::{EmailError, EmailSender, IdempotencyKey, Mailbox, OutboundEmail};
use crate::ids::{BusinessUnitId, CandidateId, JobId, OrganizationId, SchedulingLinkId};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::queue::SchedulingInvitationInput;
use crate::repo::{self, from_micros, tenant_sql};
use crate::tenancy::{TenantScope, TenantTx};

/// The sends one issuance gets.
const MAX_ATTEMPTS: i32 = 5;
/// How long a claim lasts.
const CLAIM: Duration = Duration::from_secs(45);
/// How long one send may take, inside its claim.
const SEND_DEADLINE: Duration = Duration::from_secs(15);

/// Which candidate a link is about, read without a lock: the columns are immutable.
const SUBJECT: &str = "\
SELECT business_unit_id, job_id, candidate_id FROM scheduling_links
WHERE /*tenant*/organization_id = $1 AND id = $2";

const LOCK_LINK: &str = "\
SELECT title, duration_minutes, link_version, status,
    (extract(epoch FROM expires_at) * 1000000)::bigint AS expires_at, invitation_channel,
    invitation_delivery, attempts, COALESCE(claimed_until > now(), false) AS claim_is_live,
    (status = 'booked' OR (status = 'open' AND expires_at > now())) AS usable
FROM scheduling_links
WHERE /*tenant*/organization_id = $1 AND id = $2
FOR UPDATE SKIP LOCKED";

const CLAIM_LINK: &str = "\
UPDATE scheduling_links
SET invitation_delivery = 'sending', claim_token = $3,
    claimed_until = clock_timestamp() + $4::float8 * interval '1 second', attempts = attempts + 1
WHERE /*tenant*/organization_id = $1 AND id = $2
RETURNING extract(epoch FROM (claimed_until - clock_timestamp()))::float8";

/// The second read, immediately before the send. It waits for a write in progress.
const CHECK_CLAIM: &str = "\
SELECT claim_token, invitation_delivery, link_version,
    (status = 'booked' OR (status = 'open' AND expires_at > now())) AS usable
FROM scheduling_links
WHERE /*tenant*/organization_id = $1 AND id = $2
FOR UPDATE";

/// Gives back a claim that will not send, on a link that ended without clearing it.
const RELEASE: &str = "\
UPDATE scheduling_links
SET invitation_delivery = 'pending', claimed_until = NULL, claim_token = NULL
WHERE /*tenant*/organization_id = $1 AND id = $2 AND claim_token = $3";

/// Ends a delivery that will never be sent.
const END: &str = "\
UPDATE scheduling_links
SET invitation_delivery = $3, claimed_until = NULL, claim_token = NULL,
    invitation_channel = CASE WHEN $3 = 'no_channel' THEN 'none' ELSE invitation_channel END
WHERE /*tenant*/organization_id = $1 AND id = $2";

/// The fenced result write: only the claim that sent may record.
const RECORD: &str = "\
UPDATE scheduling_links
SET invitation_delivery = $4, sent_to_digest = COALESCE($5, sent_to_digest),
    claimed_until = NULL, claim_token = NULL
WHERE /*tenant*/organization_id = $1 AND id = $2 AND claim_token = $3
  AND invitation_delivery = 'sending'";

/// What a delivery needs besides the database.
#[derive(Clone)]
pub struct Settings {
    pub sender: Arc<dyn EmailSender>,
    /// The origin of the links.
    pub public_origin: String,
    pub link_key: SchedulingLinkKey,
    pub lock_timeout: Duration,
    /// Measures how much of a claim is left when the send starts.
    pub monotonic: Arc<dyn Fn() -> Instant + Send + Sync>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Sent,
    /// The delivery ended `failed`.
    Failed,
    /// Still deliverable: try again later.
    Retry,
    /// Another delivery holds it.
    Busy,
    /// Nothing to do.
    Nothing,
}

struct Claimed {
    token: Uuid,
    unit: BusinessUnitId,
    candidate: CandidateId,
    link_version: i32,
    attempts: i32,
    message: OutboundEmail,
    recipient_digest: [u8; 32],
    claimed_at: Instant,
    budget: Duration,
}

enum Guarded {
    Send(Box<Claimed>),
    Done(Outcome),
}

/// The booking link of one version of a link.
pub fn booking_url(
    public_origin: &str,
    key: &SchedulingLinkKey,
    link_id: SchedulingLinkId,
    link_version: i32,
) -> String {
    let token = LinkToken {
        link_id,
        link_version,
    }
    .token(key);
    format!(
        "{}/schedule/open#token={token}",
        public_origin.trim_end_matches('/')
    )
}

/// Delivers the invitation of `input`, once at most per call.
pub async fn deliver(
    pool: &PgPool,
    settings: &Settings,
    input: SchedulingInvitationInput,
) -> Result<Outcome, DbError> {
    deliver_after_claim(pool, settings, input, std::future::ready(())).await
}

/// [`deliver`], with `after_claim` awaited once the claim has committed and before the second
/// read: the point where a test makes another write commit.
pub async fn deliver_after_claim(
    pool: &PgPool,
    settings: &Settings,
    input: SchedulingInvitationInput,
    after_claim: impl Future<Output = ()> + Send,
) -> Result<Outcome, DbError> {
    let scope = TenantScope::new(OrganizationId::from_uuid(input.organization_id));
    let id = SchedulingLinkId::from_uuid(input.link_id);
    let mut tx = TenantTx::begin_guarded(pool, &scope, settings.lock_timeout).await?;
    let guarded = claim(&mut tx, settings, id).await?;
    tx.commit().await?;
    let claimed = match guarded {
        Guarded::Send(claimed) => claimed,
        Guarded::Done(outcome) => return Ok(outcome),
    };
    after_claim.await;
    let mut tx = TenantTx::begin_guarded(pool, &scope, settings.lock_timeout).await?;
    let send = still_to_send(&mut tx, id, &claimed).await?;
    tx.commit().await?;
    if !send {
        return Ok(Outcome::Nothing);
    }
    // A send that could outlive the claim would let a second delivery send beside it.
    let elapsed = (settings.monotonic)().saturating_duration_since(claimed.claimed_at);
    if elapsed.saturating_add(SEND_DEADLINE) >= claimed.budget {
        return Ok(Outcome::Retry);
    }

    let sent = tokio::time::timeout(SEND_DEADLINE, settings.sender.send(claimed.message.clone()))
        .await
        .unwrap_or(Err(EmailError::Unavailable));
    let (delivery, outcome) = match &sent {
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
        let entry = NewAuditEntry {
            business_unit_id: Some(claimed.unit),
            actor: Actor::System,
            subject: Subject::Candidate(claimed.candidate),
            event: AuditEvent::SchedulingInvitationSent {
                link_id: id,
                link_version: claimed.link_version,
                channel: "email",
            },
            trace_id: None,
            occurred_at: repo::messaging_sessions::database_now(&mut tx).await?,
        };
        repo::audit_logs::append(&mut tx, &entry).await?;
        tx.commit().await?;
    }
    let mut tx = TenantTx::begin_guarded(pool, &scope, settings.lock_timeout).await?;
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(RECORD))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(claimed.token)
        .bind(delivery)
        .bind(sent.is_ok().then_some(claimed.recipient_digest.as_slice()))
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    Ok(outcome)
}

/// Whether the claimed message may still be sent: the claim is this delivery's, the link is the
/// version the message carries and still usable, and the candidate was not erased.
async fn still_to_send(
    tx: &mut TenantTx,
    id: SchedulingLinkId,
    claimed: &Claimed,
) -> Result<bool, DbError> {
    let candidate = repo::candidates::get_for_share(tx, claimed.unit, claimed.candidate)
        .await?
        .ok_or_else(|| invalid("candidate"))?;
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(CHECK_CLAIM))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_one(tx.conn())
        .await?;
    // A share, a resend or a contact change took the claim and already set the outcome.
    if row.try_get::<Option<Uuid>, _>("claim_token")? != Some(claimed.token)
        || row.try_get::<String, _>("invitation_delivery")? != "sending"
    {
        return Ok(false);
    }
    if row.try_get::<i32, _>("link_version")? == claimed.link_version
        && row.try_get::<bool, _>("usable")?
        && !candidate.is_anonymized()
    {
        return Ok(true);
    }
    sqlx::query(&tenant_sql(RELEASE))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(claimed.token)
        .execute(tx.conn())
        .await?;
    Ok(false)
}

async fn end(tx: &mut TenantTx, id: SchedulingLinkId, delivery: &str) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(END))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(delivery)
        .execute(tx.conn())
        .await?;
    Ok(())
}

fn invalid(what: &'static str) -> DbError {
    DbError::Query(format!("a scheduling invitation found no {what}").into())
}

async fn claim(
    tx: &mut TenantTx,
    settings: &Settings,
    id: SchedulingLinkId,
) -> Result<Guarded, DbError> {
    let done = |outcome| Ok(Guarded::Done(outcome));
    let organization_id = tx.organization_id();
    let subject: Option<(Uuid, Uuid, Uuid)> = sqlx::query_as(&tenant_sql(SUBJECT))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    let Some((unit, job, candidate)) = subject else {
        return done(Outcome::Nothing);
    };
    let unit = BusinessUnitId::from_uuid(unit);
    let candidate_id = CandidateId::from_uuid(candidate);
    let candidate = repo::candidates::get_for_share(tx, unit, candidate_id)
        .await?
        .ok_or_else(|| invalid("candidate"))?;
    let Some(row) = sqlx::query(&tenant_sql(LOCK_LINK))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?
    else {
        return done(Outcome::Busy);
    };
    match row.try_get::<String, _>("invitation_delivery")?.as_str() {
        "pending" => {}
        "sending" if row.try_get("claim_is_live")? => return done(Outcome::Busy),
        // A claim that expired with no result: a crash or a timeout left it.
        "sending" => {}
        _ => return done(Outcome::Nothing),
    }
    if !row.try_get::<bool, _>("usable")?
        || candidate.is_anonymized()
        || row.try_get::<String, _>("invitation_channel")? != "email"
    {
        return done(Outcome::Nothing);
    }
    let Some(email) = candidate.email.as_deref() else {
        end(tx, id, "recipient_changed").await?;
        return done(Outcome::Nothing);
    };
    let attempts: i32 = row.try_get("attempts")?;
    if attempts >= MAX_ATTEMPTS {
        end(tx, id, "failed").await?;
        return done(Outcome::Failed);
    }

    let link_version: i32 = row.try_get("link_version")?;
    let job = repo::jobs::get(tx, unit, JobId::from_uuid(job))
        .await?
        .ok_or_else(|| invalid("job"))?;
    let organization = repo::organizations::current(tx)
        .await?
        .ok_or_else(|| invalid("organization"))?;
    // Read under the link lock: a booked link gets its own text, which names no expiry.
    let booked = row.try_get::<String, _>("status")? == "booked";
    let title: Option<String> = row.try_get("title")?;
    let duration: i16 = row.try_get("duration_minutes")?;
    let (subject_line, body) = render(&Invitation {
        booked,
        country: job.content.location.country,
        locale: candidate.locale,
        organization_name: &organization.name,
        job_title: &job.content.title,
        interview_title: title.as_deref().unwrap_or_default(),
        duration_minutes: duration,
        expires_at: &from_micros(row.try_get("expires_at")?)
            .strftime("%Y-%m-%d %H:%M UTC")
            .to_string(),
        link: &booking_url(
            &settings.public_origin,
            &settings.link_key,
            id,
            link_version,
        ),
    });
    let suffix = if booked { ".booked" } else { "" };
    let key = IdempotencyKey::new(&format!(
        "scheduling-invitation.{}.{link_version}{suffix}",
        id.as_uuid()
    ));
    let message_id =
        crate::portal::new_message_id(&crate::portal::message_domain(&settings.public_origin));
    let message = Mailbox::new(email).and_then(|mailbox| {
        OutboundEmail::new(vec![mailbox], subject_line, body, key?)?.with_message_id(&message_id)
    });
    // An address the sender would refuse never becomes sendable.
    let Ok(message) = message else {
        end(tx, id, "failed").await?;
        return done(Outcome::Failed);
    };
    let recipient_digest = settings
        .link_key
        .recipient_digest(id, "email", &email.to_lowercase());
    let token = Uuid::new_v4();
    // Measured from before the claim statement, so the commit's latency counts.
    let claimed_at = (settings.monotonic)();
    let remaining: f64 = sqlx::query_scalar(&tenant_sql(CLAIM_LINK))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(token)
        .bind(CLAIM.as_secs_f64())
        .fetch_one(tx.conn())
        .await?;
    Ok(Guarded::Send(Box::new(Claimed {
        token,
        unit,
        candidate: candidate_id,
        link_version,
        attempts: attempts + 1,
        message,
        recipient_digest,
        claimed_at,
        budget: Duration::from_secs_f64(remaining.max(0.0)),
    })))
}

/// What the invitation text says. Holds the link: never log it.
struct Invitation<'a> {
    booked: bool,
    country: CountryCode,
    locale: NoticeLocale,
    organization_name: &'a str,
    job_title: &'a str,
    interview_title: &'a str,
    duration_minutes: i16,
    expires_at: &'a str,
    link: &'a str,
}

macro_rules! invitation_texts {
    ($pack:literal, $name:literal) => {
        [
            include_str!(concat!(
                "../../country_packs/",
                $pack,
                "/scheduling/",
                $name,
                ".en-US.txt"
            )),
            include_str!(concat!(
                "../../country_packs/",
                $pack,
                "/scheduling/",
                $name,
                ".pt-BR.txt"
            )),
        ]
    };
}

macro_rules! pack_texts {
    ($pack:literal) => {
        [
            invitation_texts!($pack, "invitation"),
            invitation_texts!($pack, "invitation_booked"),
        ]
    };
}

/// Each pack's texts for an open link and for a booked one.
const GENERIC: [[&str; 2]; 2] = pack_texts!("generic");
const BR: [[&str; 2]; 2] = pack_texts!("br");
const US: [[&str; 2]; 2] = pack_texts!("us");

/// The subject and body from the pack of the job's country, in the candidate's language.
fn render(invitation: &Invitation<'_>) -> (String, String) {
    let pack = match invitation.country.as_str() {
        "BR" => BR,
        "US" => US,
        _ => GENERIC,
    };
    let [open, booked] = pack;
    let [en, pt] = if invitation.booked { booked } else { open };
    let (template, duration) = match invitation.locale {
        NoticeLocale::EnUs => (en, format!("{} minutes", invitation.duration_minutes)),
        NoticeLocale::PtBr => (pt, format!("{} minutos", invitation.duration_minutes)),
    };
    let values = [
        ("{organization_name}", invitation.organization_name),
        ("{job_title}", invitation.job_title),
        ("{interview_title}", invitation.interview_title),
        ("{duration}", duration.as_str()),
        ("{expires_at}", invitation.expires_at),
        ("{link}", invitation.link),
    ];
    let (subject, body) = template.split_once("\n---\n").unwrap_or(("", template));
    (fill(subject.trim(), &values), fill(body, &values))
}

/// Fills every placeholder in one pass, so no value can bring in another.
pub(crate) fn fill(template: &str, values: &[(&str, &str)]) -> String {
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
    use super::*;

    #[test]
    fn every_invitation_text_has_a_subject_and_only_known_placeholders() {
        const ALLOWED: [&str; 6] = [
            "{organization_name}",
            "{job_title}",
            "{interview_title}",
            "{duration}",
            "{expires_at}",
            "{link}",
        ];
        for [open, booked] in [GENERIC, BR, US] {
            // A booked link does not expire, so its text names no time.
            assert!(booked.iter().all(|text| !text.contains("{expires_at}")));
            for template in [open, booked].concat() {
                assert!(template.contains("\n---\n"));
                assert!(template.contains("{link}"));
                for part in template.split('{').skip(1) {
                    let name = format!("{{{}}}", part.split('}').next().unwrap_or_default());
                    assert!(ALLOWED.contains(&name.as_str()), "{name}");
                }
            }
        }
    }

    #[test]
    fn a_value_brings_in_no_placeholder() {
        let values = [("{job_title}", "{link}"), ("{link}", "https://x")];
        assert_eq!(fill("{job_title} {link} {", &values), "{link} https://x {");
    }
}
