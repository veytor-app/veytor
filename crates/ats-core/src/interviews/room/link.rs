//! ADR 0026 A6. The only cross-tenant lookup returns the link's scope and version.
use crate::{
    auth::{password_reset::take_window, throttle::ip_key},
    extensions::interviewer::Error,
    ids::{ApplicationId, BusinessUnitId, CandidateId, InterviewId, OrganizationId},
    tenancy::SystemTx,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use jiff::Timestamp;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::{fmt, net::IpAddr, time::Duration};
use uuid::Uuid;

/// The environment variable that holds the link key.
pub const KEY_VARIABLE: &str = "INTERVIEW_LINK_KEY";

#[derive(Clone, PartialEq, Eq)]
pub struct RoomKey([u8; 32]);

impl fmt::Debug for RoomKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RoomKey([redacted])")
    }
}

impl RoomKey {
    pub fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn parse(value: &str) -> Option<Self> {
        URL_SAFE_NO_PAD
            .decode(value)
            .ok()?
            .try_into()
            .ok()
            .map(Self)
    }

    fn mac(&self, org: OrganizationId, named: &[u8]) -> Hmac<Sha256> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.0).expect("HMAC accepts 32 bytes");
        mac.update(b"veytor.interview-room.v1\0");
        mac.update(org.as_uuid().as_bytes());
        mac.update(named);
        mac
    }

    pub fn token(&self, org: OrganizationId, id: InterviewId, version: i32) -> String {
        let mut bytes = id.as_uuid().as_bytes().to_vec();
        bytes.extend_from_slice(&version.to_be_bytes());
        let tag = self.mac(org, &bytes).finalize().into_bytes();
        bytes.extend_from_slice(&tag);
        URL_SAFE_NO_PAD.encode(bytes)
    }
}

/// An authenticated identity, never authority to write. Only [`authenticate`] makes one:
/// re-check it under row locks in each transaction.
#[derive(Clone, Copy)]
pub struct RoomLink {
    pub(super) org: OrganizationId,
    pub(super) unit: BusinessUnitId,
    pub(super) candidate: CandidateId,
    pub(super) application: ApplicationId,
    pub(super) interview: InterviewId,
    pub(super) version: i32,
}

impl RoomLink {
    pub fn interview_id(&self) -> InterviewId {
        self.interview
    }
    pub fn candidate_id(&self) -> CandidateId {
        self.candidate
    }
    pub fn organization_id(&self) -> OrganizationId {
        self.org
    }
    pub fn business_unit_id(&self) -> BusinessUnitId {
        self.unit
    }
    pub fn application_id(&self) -> ApplicationId {
        self.application
    }
    /// The link version that was current when the token was checked.
    pub fn version(&self) -> i32 {
        self.version
    }
}

/// Verify the bare token extracted from the Interview authorization header.
pub async fn authenticate(pool: &PgPool, key: &RoomKey, token: &str) -> Result<RoomLink, Error> {
    if token.len() != 70 {
        return Err(Error::InvalidToken);
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(token)
        .map_err(|_| Error::InvalidToken)?;
    let (named, tag) = bytes.split_first_chunk::<20>().ok_or(Error::InvalidToken)?;
    let (id, version) = named.split_first_chunk::<16>().ok_or(Error::InvalidToken)?;
    let id = Uuid::from_bytes(*id);
    let version = i32::from_be_bytes(version.try_into().map_err(|_| Error::InvalidToken)?);
    let mut tx = SystemTx::begin(pool).await?;
    let scope: Option<(Uuid, Uuid, Uuid, Uuid, i32)> = sqlx::query_as(
        "SELECT organization_id, business_unit_id, candidate_id, application_id, link_version
         FROM interviews WHERE id = $1 AND kind = 'ai_autonomous_voice'",
    )
    .bind(id)
    .fetch_optional(tx.conn())
    .await?;
    tx.commit().await?;
    let org = OrganizationId::from_uuid(scope.map_or(Uuid::nil(), |s| s.0));
    key.mac(org, named)
        .verify_slice(tag)
        .map_err(|_| Error::InvalidToken)?;
    let (_, unit, candidate, application, current) = scope.ok_or(Error::InvalidToken)?;
    if version != current {
        return Err(Error::InvalidToken);
    }
    Ok(RoomLink {
        org,
        unit: BusinessUnitId::from_uuid(unit),
        candidate: CandidateId::from_uuid(candidate),
        application: ApplicationId::from_uuid(application),
        interview: InterviewId::from_uuid(id),
        version,
    })
}

async fn take(
    pool: &PgPool,
    now: Timestamp,
    label: &[u8],
    id: &[u8],
    seconds: i64,
    limit: i32,
) -> Result<(), Error> {
    let mut hash = Sha256::new();
    hash.update(label);
    hash.update(id);
    let start = Timestamp::from_second(now.as_second().div_euclid(seconds) * seconds)
        .map_err(|_| Error::Unavailable)?;
    if !take_window(pool, &hash.finalize().into(), start, limit).await? {
        let end = start
            .checked_add(Duration::from_secs(seconds as u64))
            .map_err(|_| Error::Unavailable)?;
        return Err(Error::RateLimited(crate::ai::clock::until(now, end)));
    }
    Ok(())
}

pub async fn admit(
    pool: &PgPool,
    key: &RoomKey,
    token: &str,
    ip: IpAddr,
    now: Timestamp,
) -> Result<RoomLink, Error> {
    take(
        pool,
        now,
        b"veytor.interview-room.ip.v1\0",
        &ip_key(ip),
        60,
        120,
    )
    .await?;
    let link = authenticate(pool, key, token).await?;
    take(
        pool,
        now,
        b"veytor.interview-room.link.v1\0",
        link.interview.as_uuid().as_bytes(),
        3600,
        600,
    )
    .await?;
    Ok(link)
}
