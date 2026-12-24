//! The candidate's side of an offer link (offers spec §7.6; ADR 0015 A3). There is no
//! `AuthContext`: the token's MAC is checked before any database read, one system-scope lookup
//! names the organization, and everything else runs in that organization's tenant transaction,
//! under the candidate lock. The result is an [`OfferContext`], which reaches one offer only.
//!
//! Every refusal is the same: `None`.

use std::net::IpAddr;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use subtle::ConstantTimeEq as _;
use uuid::Uuid;

use crate::ai::{Clock, clock};
use crate::auth::password_reset::take_window;
use crate::auth::throttle::ip_key;
use crate::candidates::identity::DigestKeys;
use crate::country_packs::{CountryPackRegistry, Disclosure, NoticeLocale, current_disclosure};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, JobId, JobOfferId, OrganizationId};
use crate::jobs::JobLanguage;
use crate::privacy::audit::{Actor, AuditAction, AuditEvent, NewAuditEntry, Subject};
use crate::repo::{self, candidates::Candidate, from_micros, record_query, tenant_sql};
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

use super::dispatch::LinkDelivery;
use super::letter::Terms;
use super::links::{OfferLink, OfferLinkKey};
use super::repository::{self, Row};
use super::{OfferStatus, contact_binding};

/// Reads per client IP per minute.
pub const IP_LIMIT: i32 = 120;
/// Reads per offer and link version per hour.
pub const OFFER_LIMIT: i32 = 300;

/// System scope: the organization of one offer, and nothing else about it.
const ORGANIZATION_OF_OFFER: &str = "SELECT organization_id FROM job_offers WHERE id = $1";

/// Which unit and candidate to lock. Both are immutable.
const SUBJECT: &str = "\
SELECT business_unit_id, candidate_id FROM job_offers
WHERE /*tenant*/organization_id = $1 AND id = $2";

const VIEWED: &str = "\
SELECT EXISTS (SELECT 1 FROM audit_logs
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND action = $3
  AND subject ->> 'kind' = 'candidate' AND subject ->> 'id' = $4
  AND details ->> 'offer_id' = $5 AND (details ->> 'link_version')::integer = $6)";

/// The keys a link is checked with.
pub struct Keys<'a> {
    pub link: &'a OfferLinkKey,
    pub digests: &'a DigestKeys,
}

/// One verified link, for one request.
struct OfferContext {
    organization: OrganizationId,
    unit: BusinessUnitId,
    candidate: Candidate,
    row: Row,
}

/// An offer that can be read and answered.
pub struct OpenOffer {
    pub organization_name: String,
    pub organization_slug: String,
    pub business_unit_name: String,
    pub job_title: String,
    pub language: JobLanguage,
    pub letter: String,
    pub letter_sha256: String,
    pub terms: Terms,
    pub expires_at: Timestamp,
    pub disclosure: &'static Disclosure,
    /// False when no receipt will be emailed: a shared link, or a candidate without an email.
    pub notified_by_email: bool,
}

/// An offer past its expiry discloses no content.
pub struct ExpiredOffer {
    pub organization_name: String,
    pub organization_slug: String,
    pub language: JobLanguage,
    pub expires_at: Timestamp,
}

pub enum Current {
    Open(Box<OpenOffer>),
    Expired(ExpiredOffer),
}

fn counter_key(scope: &[u8], value: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"talvoro.offer-link.");
    hasher.update(scope);
    hasher.update(b".v1\0");
    hasher.update(value);
    hasher.finalize().into()
}

/// Takes one use of the window of `length` that holds `now`, or says how long it lasts still.
async fn take(
    pool: &PgPool,
    key: [u8; 32],
    limit: i32,
    length: Duration,
    now: Timestamp,
) -> Result<Result<(), Duration>, DbError> {
    let seconds = i64::try_from(length.as_secs()).unwrap_or(i64::MAX).max(1);
    let start = now
        .checked_sub(SignedDuration::from_secs(
            now.as_second().rem_euclid(seconds),
        ))
        .unwrap_or(now);
    if take_window(pool, &key, start, limit).await? {
        Ok(Ok(()))
    } else {
        Ok(Err(clock::until(now, clock::add(start, length))))
    }
}

/// Counts one request from `ip`.
pub async fn take_ip(
    pool: &PgPool,
    ip: IpAddr,
    now: Timestamp,
) -> Result<Result<(), Duration>, DbError> {
    let key = counter_key(b"ip", &ip_key(ip));
    take(pool, key, IP_LIMIT, Duration::from_secs(60), now).await
}

/// Counts one request for the offer a verified token names. Each link version has its own
/// window: an ended link keeps a valid MAC, and its holder must not use up the current link's.
pub async fn take_offer(
    pool: &PgPool,
    link: OfferLink,
    now: Timestamp,
) -> Result<Result<(), Duration>, DbError> {
    let mut value = link.offer_id.as_uuid().as_bytes().to_vec();
    value.extend_from_slice(&link.link_version.to_be_bytes());
    let key = counter_key(b"offer", &value);
    take(pool, key, OFFER_LIMIT, Duration::from_secs(3600), now).await
}

async fn organization_of(pool: &PgPool, offer: JobOfferId) -> Result<Option<Uuid>, DbError> {
    let mut tx = SystemTx::begin(pool).await?;
    record_query(ORGANIZATION_OF_OFFER);
    let organization = sqlx::query_scalar(ORGANIZATION_OF_OFFER)
        .bind(offer.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    tx.commit().await?;
    Ok(organization)
}

/// Checks the link's offer against what is true now, under the candidate lock and then the
/// offer's.
async fn verify(
    tx: &mut TenantTx,
    keys: &Keys<'_>,
    link: OfferLink,
) -> Result<Option<OfferContext>, DbError> {
    let organization = tx.organization_id();
    let subject: Option<(Uuid, Uuid)> = sqlx::query_as(&tenant_sql(SUBJECT))
        .bind(organization.as_uuid())
        .bind(link.offer_id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    let Some((unit, candidate)) = subject else {
        return Ok(None);
    };
    let unit = BusinessUnitId::from_uuid(unit);
    let candidate = CandidateId::from_uuid(candidate);
    let Some(candidate) = repo::candidates::get_for_share(tx, unit, candidate).await? else {
        return Ok(None);
    };
    // The lock also makes `offer.viewed` once per version.
    let Some(row) = repository::get(tx, unit, link.offer_id, true).await? else {
        return Ok(None);
    };
    if candidate.is_anonymized() || row.link_version != link.link_version {
        return Ok(None);
    }
    // A phone-bound version also needs a proof, which no operation grants yet.
    if row.link_delivery.as_deref().and_then(LinkDelivery::parse) == Some(LinkDelivery::Phone) {
        return Ok(None);
    }
    let binding = contact_binding(keys.digests, organization, &candidate);
    let bound = row
        .recipient_email_sha256
        .as_deref()
        .is_some_and(|digest| bool::from(digest.as_bytes().ct_eq(binding.as_bytes())));
    // The signed copy of an answered offer comes with the accept and the decline.
    if !bound || row.status()? != OfferStatus::SentToCandidate {
        return Ok(None);
    }
    Ok(Some(OfferContext {
        organization,
        unit,
        candidate,
        row,
    }))
}

/// What the holder of `link` reads now. The clock is read once, under the locks: a request that
/// waited past the expiry discloses no content.
pub async fn current(
    pool: &PgPool,
    keys: &Keys<'_>,
    link: OfferLink,
    lock_timeout: Duration,
    clock: &dyn Clock,
) -> Result<Option<Current>, DbError> {
    let Some(organization) = organization_of(pool, link.offer_id).await? else {
        return Ok(None);
    };
    let scope = TenantScope::new(OrganizationId::from_uuid(organization));
    let mut tx = TenantTx::begin_guarded(pool, &scope, lock_timeout).await?;
    let Some(context) = verify(&mut tx, keys, link).await? else {
        return Ok(None);
    };
    let read = read(&mut tx, &context, clock.now()).await?;
    tx.commit().await?;
    Ok(Some(read))
}

fn missing(what: &'static str) -> DbError {
    DbError::Query(format!("an offer read found no {what}").into())
}

async fn read(
    tx: &mut TenantTx,
    context: &OfferContext,
    now: Timestamp,
) -> Result<Current, DbError> {
    let row = &context.row;
    let expires_at = from_micros(row.expires_at.ok_or_else(|| missing("expiry"))?);
    let job = repo::jobs::get(tx, context.unit, JobId::from_uuid(row.job_id))
        .await?
        .ok_or_else(|| missing("job"))?;
    let organization = repo::organizations::current(tx)
        .await?
        .ok_or_else(|| missing("organization"))?;
    if now >= expires_at {
        return Ok(Current::Expired(ExpiredOffer {
            organization_name: organization.name,
            organization_slug: organization.slug,
            language: job.content.language,
            expires_at,
        }));
    }
    let unit = repo::business_units::get(tx, context.unit)
        .await?
        .ok_or_else(|| missing("unit"))?;
    let pack = CountryPackRegistry::for_country(job.content.location.country).id();
    let locale: NoticeLocale = context.candidate.locale;
    let disclosure =
        current_disclosure(pack, locale).ok_or_else(|| missing("disclosure of the pack"))?;
    let open = OpenOffer {
        business_unit_name: unit
            .branding_config
            .display_name
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| organization.name.clone()),
        organization_name: organization.name,
        organization_slug: organization.slug,
        job_title: job.content.title,
        language: job.content.language,
        letter: row
            .rendered_letter
            .clone()
            .ok_or_else(|| missing("letter"))?,
        letter_sha256: hex::encode(
            row.letter_sha256
                .as_deref()
                .ok_or_else(|| missing("letter digest"))?,
        ),
        terms: row
            .terms_snapshot
            .as_ref()
            .ok_or_else(|| missing("terms"))?
            .0
            .clone(),
        expires_at,
        disclosure,
        notified_by_email: context.candidate.email.is_some()
            && row.link_delivery.as_deref().and_then(LinkDelivery::parse)
                != Some(LinkDelivery::Shared),
    };
    record_view(tx, context, now).await?;
    Ok(Current::Open(Box::new(open)))
}

async fn record_view(
    tx: &mut TenantTx,
    context: &OfferContext,
    now: Timestamp,
) -> Result<(), DbError> {
    let offer_id = JobOfferId::from_uuid(context.row.id);
    let viewed: bool = sqlx::query_scalar(&tenant_sql(VIEWED))
        .bind(context.organization.as_uuid())
        .bind(context.unit.as_uuid())
        .bind(AuditAction::OfferViewed.as_str())
        .bind(context.row.candidate_id.to_string())
        .bind(offer_id.as_uuid().to_string())
        .bind(context.row.link_version)
        .fetch_one(tx.conn())
        .await?;
    if viewed {
        return Ok(());
    }
    let candidate = CandidateId::from_uuid(context.row.candidate_id);
    let entry = NewAuditEntry {
        business_unit_id: Some(context.unit),
        actor: Actor::Candidate(candidate),
        subject: Subject::Candidate(candidate),
        event: AuditEvent::OfferViewed {
            offer_id,
            link_version: context.row.link_version,
        },
        trace_id: None,
        occurred_at: now,
    };
    repo::audit_logs::append(tx, &entry).await?;
    Ok(())
}
