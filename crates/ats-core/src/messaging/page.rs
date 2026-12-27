//! The candidate's screening page (spec §7.13, ADR 0018 A9), read only. There is no
//! `AuthContext`: the caller checks the token's MAC before any database read, one system-scope
//! lookup names the organization, and everything else runs in that organization's tenant
//! transaction. Every refusal is the same: `None`.
//!
//! A link stays readable after its session has ended, because a candidate must be able to learn
//! how to withdraw a consent later. It stops when the link may be in another person's hands: the
//! recipient was corrected or is unverified, or the candidate was erased.

use std::net::IpAddr;
use std::time::Duration;

use jiff::Timestamp;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::throttle::ip_key;
use crate::candidates;
use crate::country_packs::{
    CountryCode, CountryPackRegistry, NoticeKind, NoticeLocale, NoticeValues, Purpose,
};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, JobId, OrganizationId};
use crate::offers::access::take;
use crate::portal::portal_path;
use crate::privacy::guard;
use crate::repo::{self, messaging_sessions as sessions};
use crate::tenancy::{TenantScope, TenantTx};

use super::ChannelKind;
use super::session::{EndReason, SessionStatus};
use super::start::NOTICES;

/// Reads per client IP per minute (ADR 0018 A9).
pub const IP_LIMIT: i32 = 60;

/// The purposes that a choice of AI review grants.
const AI_PURPOSES: [Purpose; 2] = [Purpose::AiScoring, Purpose::InterviewRecording];

/// A notice as the page shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageNotice {
    pub kind: NoticeKind,
    pub version: u32,
    pub text: String,
}

/// What a link's holder reads. It holds nothing about the candidate but their
/// recorded choice and the AI consents of that choice that have ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub organization_name: String,
    pub job_title: String,
    pub locale: NoticeLocale,
    pub channel: ChannelKind,
    pub open: bool,
    /// `pending`, `granted`, or `declined`.
    pub ai_review: String,
    /// `number_unverified`, when a grant was refused.
    pub ai_review_refusal: Option<String>,
    /// The purposes of a granted `ai_review` that have no active consent now.
    pub ai_consents_ended: Vec<Purpose>,
    pub notices: Vec<PageNotice>,
    pub privacy_portal_url: String,
    pub privacy_contact_email: Option<String>,
}

/// Counts one request from `ip`, or says how long the window still lasts.
pub async fn take_ip(
    pool: &PgPool,
    ip: IpAddr,
    now: Timestamp,
) -> Result<Result<(), Duration>, DbError> {
    let mut hasher = Sha256::new();
    hasher.update(b"talvoro.screening-page.ip.v1\0");
    hasher.update(ip_key(ip));
    take(
        pool,
        hasher.finalize().into(),
        IP_LIMIT,
        Duration::from_secs(60),
        now,
    )
    .await
}

/// The page of `session`, which the caller took from a verified page token.
pub async fn read(
    pool: &PgPool,
    session: Uuid,
    public_origin: &str,
    lock_timeout: Duration,
    now: Timestamp,
) -> Result<Option<Page>, DbError> {
    let Some(organization) = sessions::organization_of(pool, session).await? else {
        return Ok(None);
    };
    let scope = TenantScope::new(OrganizationId::from_uuid(organization));
    let mut tx = TenantTx::begin_guarded(pool, &scope, lock_timeout).await?;
    let page = load(&mut tx, session, public_origin, now).await?;
    tx.commit().await?;
    Ok(page)
}

fn invalid(what: &'static str) -> DbError {
    DbError::Query(format!("a screening page read found no valid {what}").into())
}

async fn load(
    tx: &mut TenantTx,
    session: Uuid,
    public_origin: &str,
    now: Timestamp,
) -> Result<Option<Page>, DbError> {
    let Some(row) = sessions::page(tx, session).await? else {
        return Ok(None);
    };
    let ended_for = row.end_reason.as_deref().and_then(EndReason::parse);
    if row.anonymized
        || row.recipient_unverified
        || matches!(
            ended_for,
            Some(EndReason::RecipientChanged | EndReason::CandidateErased)
        )
    {
        return Ok(None);
    }
    let unit_id = BusinessUnitId::from_uuid(row.business_unit_id);
    let organization = repo::organizations::current(tx)
        .await?
        .ok_or_else(|| invalid("organization"))?;
    let unit = repo::business_units::get(tx, unit_id)
        .await?
        .ok_or_else(|| invalid("business unit"))?;
    let job = repo::jobs::get(tx, unit_id, JobId::from_uuid(row.job_id))
        .await?
        .ok_or_else(|| invalid("job"))?;
    let locale = NoticeLocale::parse(&row.locale).ok_or_else(|| invalid("locale"))?;
    let country = CountryCode::parse(&unit.country_code).ok_or_else(|| invalid("country"))?;
    // The unit's own profile, as a phone session reads it (ADR 0010 section 5): its notices are
    // the ones the session recorded, whatever the candidate's residence.
    let profile = CountryPackRegistry::privacy_profile(country);
    let privacy_portal_url = format!(
        "{}{}",
        public_origin.trim_end_matches('/'),
        portal_path(&organization.slug)
    );
    let privacy_contact_email = unit.privacy_contact_email.clone().filter(|c| !c.is_empty());
    let values = NoticeValues {
        organization_name: organization.name,
        business_unit_name: unit.name.clone(),
        privacy_contact: privacy_contact_email.clone().unwrap_or_default(),
        retention_days: candidates::retention_days(&profile, unit.retention_days),
        portal_url: privacy_portal_url.clone(),
    };
    let notices = NOTICES
        .into_iter()
        .map(|kind| {
            let notice = profile.notices.get(kind, locale);
            PageNotice {
                kind,
                version: notice.version(),
                text: notice.render_neutral(&values),
            }
        })
        .collect();
    let ai_consents_ended = if row.ai_review == "granted" {
        let candidate = CandidateId::from_uuid(row.candidate_id);
        guard::inactive_purposes(tx, unit_id, candidate, &AI_PURPOSES, now).await?
    } else {
        Vec::new()
    };
    Ok(Some(Page {
        // The name the chat messages give.
        organization_name: unit.branding_config.display_name.unwrap_or(unit.name),
        job_title: job.content.title,
        locale,
        channel: ChannelKind::parse(&row.channel).ok_or_else(|| invalid("channel"))?,
        open: SessionStatus::parse(&row.status)
            .ok_or_else(|| invalid("status"))?
            .is_open(),
        ai_review: row.ai_review,
        ai_review_refusal: row.ai_review_refusal,
        ai_consents_ended,
        notices,
        privacy_portal_url,
        privacy_contact_email,
    }))
}
