//! API keys (spec §5.5, §7.7; ADR 0003 §4; ADR 0007 §1).
//!
//! A key is `tlv_<key_id>_<secret>`:
//!
//! - `key_id`: 10 random bytes as 16 lowercase base32 characters (RFC 4648, no padding). Public:
//!   safe in logs and on screen, and `tlv_<key_id>` is the key's display prefix.
//! - `secret`: 32 random bytes as 52 lowercase base32 characters.
//!
//! So every key matches `tlv_[a-z2-7]{16}_[a-z2-7]{52}`. The full key is shown once, at
//! creation; only the SHA-256 of the secret's bytes is stored.
//!
//! [`resolve`] is the system-scope lookup of ADR 0003 §1 for Bearer authentication: it finds
//! the row by its key ID, compares the secret hashes in constant time, and refuses a revoked,
//! expired, or out-of-contract (§5.5) key, writing nothing. [`record_use`] records an accepted
//! key's use at most once per minute: the `UPDATE` predicate is rechecked by PostgreSQL after
//! a concurrent update, so exactly one request writes in each one-minute window and the time
//! never moves backwards.
//!
//! [`issue`] and [`revoke`] are the two key writes. Each runs in one guarded transaction
//! ([`TenantTx::begin_guarded`]) that takes, in this order, the organization row
//! (`FOR NO KEY UPDATE`), for a revocation the target key's row (`FOR UPDATE`), the caller's
//! `users` row (`FOR SHARE`), and the caller's `sessions` row (`FOR SHARE`). It reads the clock
//! after the last lock and decides on those rows, never on the permissions the request was
//! authenticated with: a session that a reset, a password change, a deactivation, or a sign-out
//! ended, or a caller demoted while the request was in flight, never leaves a stored key or a
//! revocation behind (ADR 0007 §1).

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use argon2::password_hash::rand_core::{OsRng, RngCore};
use jiff::Timestamp;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use subtle::ConstantTimeEq;

use crate::ai::Clock;
use crate::auth::permissions::{ApiKeyGrant, BusinessUnitRole, OrgPermission, Permissions};
use crate::auth::sessions::SessionPrincipal;
use crate::auth::{OrgRole, UserStatus};
use crate::db::DbError;
use crate::ids::{ApiKeyId, BusinessUnitId, OrganizationId, UserId};
use crate::repo;
use crate::repo::api_keys::{ApiKey, NewApiKey};
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// The fixed prefix of every key, so secret scanners and log redaction recognize one.
pub const PREFIX: &str = "tlv_";
/// The bytes of a key ID.
const KEY_ID_BYTES: usize = 10;
/// The bytes of a secret.
const SECRET_BYTES: usize = 32;
/// The base32 length of a key ID.
pub const KEY_ID_LEN: usize = 16;
/// The base32 length of a secret.
pub const SECRET_LEN: usize = 52;
/// The most characters a key's name may have (spec §5.5).
pub const MAX_NAME_CHARS: usize = 80;

const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// RFC 4648 base32, lowercase, without padding.
pub(crate) fn base32(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(5) * 8);
    let mut buffer: u32 = 0;
    let mut bits = 0;
    for &byte in bytes {
        buffer = (buffer << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(char::from(ALPHABET[((buffer >> bits) & 31) as usize]));
        }
    }
    if bits > 0 {
        out.push(char::from(ALPHABET[((buffer << (5 - bits)) & 31) as usize]));
    }
    out
}

/// The bytes of lowercase base32 `text` of exactly `N` bytes, in its one canonical spelling (the
/// unused low bits of the last character are zero); `None` otherwise.
fn from_base32<const N: usize>(text: &str) -> Option<[u8; N]> {
    let mut out = Vec::with_capacity(N);
    let mut buffer: u32 = 0;
    let mut bits = 0;
    for c in text.bytes() {
        let value = ALPHABET.iter().position(|&a| a == c)? as u32;
        buffer = (buffer << 5) | value;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
        buffer &= (1 << bits) - 1;
    }
    if buffer != 0 {
        return None;
    }
    let bytes: [u8; N] = out.try_into().ok()?;
    (base32(&bytes) == text).then_some(bytes)
}

/// A full API key. `Debug` never shows the secret.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiKeyToken {
    key_id: String,
    secret: [u8; SECRET_BYTES],
    encoded: String,
}

impl ApiKeyToken {
    /// A new key from the operating system's random source.
    pub fn generate() -> Self {
        let mut key_id = [0u8; KEY_ID_BYTES];
        OsRng.fill_bytes(&mut key_id);
        let mut secret = [0u8; SECRET_BYTES];
        OsRng.fill_bytes(&mut secret);
        let key_id = base32(&key_id);
        let encoded = format!("{PREFIX}{key_id}_{}", base32(&secret));
        Self {
            key_id,
            secret,
            encoded,
        }
    }

    /// Parses a presented key. Anything but `tlv_[a-z2-7]{16}_[a-z2-7]{52}` in its canonical
    /// spelling is `None`.
    pub fn parse(value: &str) -> Option<Self> {
        let rest = value.strip_prefix(PREFIX)?;
        let (key_id, secret) = rest.split_once('_')?;
        if key_id.len() != KEY_ID_LEN || secret.len() != SECRET_LEN {
            return None;
        }
        from_base32::<KEY_ID_BYTES>(key_id)?;
        let secret = from_base32::<SECRET_BYTES>(secret)?;
        Some(Self {
            key_id: key_id.to_owned(),
            secret,
            encoded: value.to_owned(),
        })
    }

    /// The public key ID.
    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    /// `tlv_<key_id>`: identifies the key and cannot authenticate.
    pub fn display_prefix(&self) -> String {
        display_prefix(&self.key_id)
    }

    /// The SHA-256 of the secret's bytes, the only form stored.
    pub fn secret_hash(&self) -> [u8; 32] {
        Sha256::digest(self.secret).into()
    }

    /// The full key. Return it to the creator once; never log or store it.
    pub fn expose(&self) -> &str {
        &self.encoded
    }
}

impl fmt::Debug for ApiKeyToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ApiKeyToken({PREFIX}{}_[REDACTED])", self.key_id)
    }
}

/// `tlv_<key_id>`.
pub fn display_prefix(key_id: &str) -> String {
    format!("{PREFIX}{key_id}")
}

/// The role column of a stored key: `admin`, or a business unit role. A stored row may hold a
/// role the API never issues (`client_reviewer`, written by another build or by hand).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GrantRole {
    Admin,
    Unit(BusinessUnitRole),
}

impl GrantRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Unit(role) => role.as_str(),
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "admin" => Some(Self::Admin),
            other => BusinessUnitRole::parse(other).map(Self::Unit),
        }
    }
}

/// A key's grant as stored: its role and its unit. Only some of these are grants of §5.5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StoredGrant {
    pub role: GrantRole,
    pub business_unit_id: Option<BusinessUnitId>,
}

impl StoredGrant {
    /// The grant of spec §5.5 this row holds, or `None` for one outside it: a `client_reviewer`
    /// role, a business unit role without a unit, or `admin` with a unit. The rule is the same in
    /// both editions.
    pub fn supported(&self) -> Option<ApiKeyGrant> {
        match (self.role, self.business_unit_id) {
            (GrantRole::Admin, None) => Some(ApiKeyGrant::OrganizationAdmin),
            (GrantRole::Unit(role), Some(business_unit_id)) if issuable(role) => {
                Some(ApiKeyGrant::BusinessUnit {
                    business_unit_id,
                    role,
                })
            }
            _ => None,
        }
    }
}

impl From<ApiKeyGrant> for StoredGrant {
    fn from(grant: ApiKeyGrant) -> Self {
        match grant {
            ApiKeyGrant::OrganizationAdmin => Self {
                role: GrantRole::Admin,
                business_unit_id: None,
            },
            ApiKeyGrant::BusinessUnit {
                business_unit_id,
                role,
            } => Self {
                role: GrantRole::Unit(role),
                business_unit_id: Some(business_unit_id),
            },
        }
    }
}

/// Whether a key may carry this business unit role (spec §5.5): never `client_reviewer`, in
/// either build. An external client's reviewers are people with their own sign-in.
pub fn issuable(role: BusinessUnitRole) -> bool {
    match role {
        BusinessUnitRole::Recruiter
        | BusinessUnitRole::HiringManager
        | BusinessUnitRole::Interviewer => true,
        BusinessUnitRole::ClientReviewer => false,
    }
}

/// Why a key write was refused. Nothing was stored or revoked.
#[derive(Debug, thiserror::Error)]
pub enum KeyWriteError {
    /// The caller's session ended or expired, or the caller is no longer an active user, on the
    /// rows read under the locks: `401 unauthenticated`.
    #[error("the caller is no longer authenticated")]
    Unauthenticated,
    /// The caller no longer holds `api_keys.manage`: `403 forbidden`.
    #[error("the caller may not manage API keys")]
    Forbidden,
    /// The grant's business unit, or the key to revoke, is not in the caller's organization:
    /// `404 not-found`.
    #[error("not found")]
    NotFound,
    /// The grant falls outside the API-key roles in either edition.
    #[error("the grant is not supported")]
    UnsupportedGrant,
    /// The grant's business unit is archived: `422`, code `grant.archived_unit`.
    #[error("the business unit is archived")]
    ArchivedUnit,
    /// The requested expiry is not after the decision time: `422`, code `expires_at.in_past`.
    #[error("the expiry has passed")]
    ExpiryPassed,
    /// A key that is not revoked already has the name: `409 conflict`.
    #[error("the name is taken")]
    NameTaken,
    /// The unit already has a relay key that is not revoked: `409 conflict`.
    #[error("the unit has a relay key")]
    RelayTaken,
    /// The database failed. [`DbError::LockTimeout`] when a lock was not granted in time.
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<sqlx::Error> for KeyWriteError {
    fn from(err: sqlx::Error) -> Self {
        Self::Db(err.into())
    }
}

/// A key to create. `name` is already trimmed and validated.
#[derive(Debug, Clone, Copy)]
pub struct IssueRequest<'a> {
    pub name: &'a str,
    pub grant: ApiKeyGrant,
    pub expires_at: Option<Timestamp>,
    /// Makes the key its unit's inbound relay key, which holds no permission.
    pub inbound_email_relay: bool,
}

/// A created key and the full key, shown this once.
#[derive(Debug)]
pub struct Issued {
    pub key: ApiKey,
    pub token: ApiKeyToken,
}

/// The timing of one guarded key write.
#[derive(Clone, Copy)]
pub struct Guard<'a> {
    /// Read once, after the last lock is held: the decision time.
    pub clock: &'a dyn Clock,
    /// Bounds every lock wait (ADR 0007 §1).
    pub lock_timeout: Duration,
}

/// Re-reads the caller under the locks of ADR 0007 §1 (its `users` row, then its `sessions` row,
/// both `FOR SHARE`), then reads the clock: the decision time. The caller must still be an active
/// user whose session exists and has passed neither expiry at that time, and must still hold
/// `api_keys.manage`.
pub(crate) async fn recheck_caller(
    tx: &mut TenantTx,
    caller: &SessionPrincipal,
    clock: &dyn Clock,
) -> Result<Timestamp, KeyWriteError> {
    let standing = repo::users::share_standing(tx, caller.user_id()).await?;
    let session = repo::sessions::share_times(tx, caller.session_id()).await?;
    let now = clock.now();
    let Some(standing) = standing else {
        return Err(KeyWriteError::Unauthenticated);
    };
    if standing.status != Some(UserStatus::Active) {
        return Err(KeyWriteError::Unauthenticated);
    }
    let Some(session) = session else {
        return Err(KeyWriteError::Unauthenticated);
    };
    if session.user_id != caller.user_id() || session.revoked_or_expired(now) {
        return Err(KeyWriteError::Unauthenticated);
    }
    let role = standing.org_role.ok_or(KeyWriteError::Unauthenticated)?;
    if !holds_key_management(role) {
        return Err(KeyWriteError::Forbidden);
    }
    Ok(now)
}

/// Whether a user of this organization role holds `api_keys.manage` (spec §6.2). The permission
/// is organization-wide, so business unit memberships never grant it.
fn holds_key_management(role: OrgRole) -> bool {
    Permissions::for_user(role, &BTreeMap::new()).has(OrgPermission::ApiKeysManage)
}

/// An authenticated API key: who the caller is and the scope to open tenant transactions
/// with. `created_by` is audit metadata only: the key never acts as its creator (§7.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApiKeyPrincipal {
    pub scope: TenantScope,
    pub api_key_id: ApiKeyId,
    pub grant: ApiKeyGrant,
    pub created_by: UserId,
    /// The unit's inbound relay key: it holds no permission and reaches one operation.
    pub inbound_email_relay: bool,
}

impl ApiKeyPrincipal {
    pub fn organization_id(&self) -> OrganizationId {
        self.scope.organization_id()
    }
}

/// Whether the stored secret hash equals the presented one, compared in constant time
/// (ADR 0003 §4): `ct_eq` rejects a length mismatch without an early exit on the bytes.
pub(crate) fn secret_matches(stored: &[u8], presented: &[u8; 32]) -> bool {
    bool::from(stored.ct_eq(presented.as_slice()))
}

const FIND: &str = "\
SELECT id, organization_id, secret_hash, grant_role, business_unit_id, created_by,
       inbound_email_relay,
       (extract(epoch FROM expires_at) * 1000000)::bigint AS expires_at,
       revoked_at IS NOT NULL AS revoked
FROM api_keys
WHERE key_id = $1 AND kind = 'organization'";

/// Records a use of an accepted key, at most once per minute (spec §5.5, item 11). The
/// row is claimed `FOR NO KEY UPDATE SKIP LOCKED` inside the statement, so a row another
/// transaction holds (a revocation, a concurrent write) is skipped at once and the request
/// never waits on it: the use is simply not recorded this time, and the next due request
/// writes it. The claim rechecks the due predicate on the committed row: a concurrent
/// update that commits first makes the second write a no-op, and a request whose time is
/// older than the stored one writes nothing, so the value never moves backwards.
const TOUCH: &str = "\
UPDATE api_keys SET last_used_at = to_timestamp($3::float8 / 1000000)
WHERE id IN (
    SELECT id FROM api_keys
    WHERE organization_id = $1 AND id = $2 AND revoked_at IS NULL
      AND (last_used_at IS NULL
           OR last_used_at <= to_timestamp($3::float8 / 1000000) - interval '60 seconds')
    FOR NO KEY UPDATE SKIP LOCKED)";

/// System scope: the principal of `presented` (the value of an `Authorization: Bearer`
/// header), if it is a well-formed key whose row exists, whose secret matches, that is
/// neither revoked nor expired at `now`, and whose stored grant §5.5 allows. Every other
/// case is `None`, so invalid, revoked, expired, and out-of-contract keys get the same
/// `401`. This lookup writes nothing: usage is recorded only after the request accepts the
/// principal ([`record_use`]), never here.
pub async fn resolve(
    pool: &PgPool,
    presented: &str,
    now: Timestamp,
) -> Result<Option<ApiKeyPrincipal>, DbError> {
    let Some(token) = ApiKeyToken::parse(presented) else {
        return Ok(None);
    };
    let mut tx = SystemTx::begin(pool).await?;
    let row = sqlx::query(FIND)
        .bind(token.key_id())
        .fetch_optional(tx.conn())
        .await?;
    tx.commit().await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let stored: Vec<u8> = row.try_get("secret_hash")?;
    let revoked: bool = row.try_get("revoked")?;
    let expires_at: Option<i64> = row.try_get("expires_at")?;
    let expired = expires_at.is_some_and(|at| now >= crate::repo::from_micros(at));
    if revoked || expired || !secret_matches(&stored, &token.secret_hash()) {
        return Ok(None);
    }
    let role: String = row.try_get("grant_role")?;
    let Some(role) = GrantRole::parse(&role) else {
        return Ok(None);
    };
    let Some(grant) = StoredGrant {
        role,
        business_unit_id: row
            .try_get::<Option<uuid::Uuid>, _>("business_unit_id")?
            .map(BusinessUnitId::from_uuid),
    }
    .supported() else {
        return Ok(None);
    };
    Ok(Some(ApiKeyPrincipal {
        scope: TenantScope::new(OrganizationId::from_uuid(row.try_get("organization_id")?)),
        api_key_id: ApiKeyId::from_uuid(row.try_get("id")?),
        grant,
        created_by: UserId::from_uuid(row.try_get("created_by")?),
        inbound_email_relay: row.try_get("inbound_email_relay")?,
    }))
}

/// Records a use of the accepted `key` at `now`, at most once per minute (§5.5). It never
/// waits for a row another transaction holds: that use is skipped (see `TOUCH`). Called
/// only after authentication accepted the key as the request's principal (§7.1 step 4):
/// never for a key a request's `Origin` check or authentication rejected, and never for a
/// key a public route ignored.
pub async fn record_use(
    pool: &PgPool,
    key: &ApiKeyPrincipal,
    now: Timestamp,
) -> Result<(), DbError> {
    touch(pool, &key.scope, key.api_key_id, now).await
}

/// [`record_use`] for a key of either kind.
pub(crate) async fn touch(
    pool: &PgPool,
    scope: &TenantScope,
    api_key_id: ApiKeyId,
    now: Timestamp,
) -> Result<(), DbError> {
    let mut tx = TenantTx::begin(pool, scope).await?;
    sqlx::query(TOUCH)
        .bind(scope.organization_id().as_uuid())
        .bind(api_key_id.as_uuid())
        .bind(crate::repo::micros(now))
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Creates a key for `caller`, whose session the request resolved (spec §7.7, ADR 0007 §1).
pub async fn issue(
    pool: &PgPool,
    caller: &SessionPrincipal,
    request: IssueRequest<'_>,
    guard: Guard<'_>,
) -> Result<Issued, KeyWriteError> {
    let mut tx = TenantTx::begin_guarded(pool, caller.scope(), guard.lock_timeout).await?;
    repo::organizations::lock(&mut tx).await?;
    let now = recheck_caller(&mut tx, caller, guard.clock).await?;
    if let ApiKeyGrant::BusinessUnit {
        business_unit_id,
        role,
    } = request.grant
    {
        if !issuable(role) {
            return Err(KeyWriteError::UnsupportedGrant);
        }
        let unit = repo::business_units::get(&mut tx, business_unit_id)
            .await?
            .ok_or(KeyWriteError::NotFound)?;
        if unit.is_archived() {
            return Err(KeyWriteError::ArchivedUnit);
        }
    }
    if request
        .expires_at
        .is_some_and(|at| crate::repo::micros(at) <= crate::repo::micros(now))
    {
        return Err(KeyWriteError::ExpiryPassed);
    }
    if repo::api_keys::name_taken(&mut tx, request.name).await? {
        return Err(KeyWriteError::NameTaken);
    }
    if request.inbound_email_relay {
        let ApiKeyGrant::BusinessUnit {
            business_unit_id, ..
        } = request.grant
        else {
            return Err(KeyWriteError::UnsupportedGrant);
        };
        if repo::api_keys::relay_taken(&mut tx, business_unit_id).await? {
            return Err(KeyWriteError::RelayTaken);
        }
    }
    let token = ApiKeyToken::generate();
    let new = NewApiKey {
        id: ApiKeyId::new(),
        token: &token,
        name: request.name,
        grant: request.grant,
        created_by: caller.user_id(),
        now,
        expires_at: request.expires_at,
    };
    let key = if request.inbound_email_relay {
        repo::api_keys::create_relay(&mut tx, &new).await?
    } else {
        repo::api_keys::create(&mut tx, &new).await?
    };
    tx.commit().await?;
    Ok(Issued { key, token })
}

/// What [`revoke`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Revocation {
    /// The key was active and is now revoked.
    Revoked,
    /// The key was already revoked: nothing changed.
    AlreadyRevoked,
}

/// Revokes a key of `caller`'s organization (spec §7.7, ADR 0007 §1). Idempotent.
pub async fn revoke(
    pool: &PgPool,
    caller: &SessionPrincipal,
    id: ApiKeyId,
    guard: Guard<'_>,
) -> Result<Revocation, KeyWriteError> {
    let mut tx = TenantTx::begin_guarded(pool, caller.scope(), guard.lock_timeout).await?;
    repo::organizations::lock(&mut tx).await?;
    // The target before the caller's rows, so no row of the caller's account is held while the
    // request waits for it. A key that is not there is answered after the caller is checked.
    let target = repo::api_keys::lock(&mut tx, id).await?;
    let now = recheck_caller(&mut tx, caller, guard.clock).await?;
    let target = target.ok_or(KeyWriteError::NotFound)?;
    if target.revoked_at.is_some() {
        return Ok(Revocation::AlreadyRevoked);
    }
    repo::api_keys::revoke(&mut tx, id, now).await?;
    tx.commit().await?;
    Ok(Revocation::Revoked)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn shaped(key: &str) -> bool {
        let Some(rest) = key.strip_prefix("tlv_") else {
            return false;
        };
        let Some((id, secret)) = rest.split_once('_') else {
            return false;
        };
        let lower32 = |s: &str| s.bytes().all(|b| matches!(b, b'a'..=b'z' | b'2'..=b'7'));
        id.len() == 16 && secret.len() == 52 && lower32(id) && lower32(secret)
    }

    #[test]
    fn generated_keys_match_the_documented_shape_and_round_trip() {
        for _ in 0..64 {
            let token = ApiKeyToken::generate();
            assert!(shaped(token.expose()));
            assert_eq!(token.display_prefix(), format!("tlv_{}", token.key_id()));
            let parsed = ApiKeyToken::parse(token.expose()).unwrap();
            assert!(parsed.secret_hash() == token.secret_hash());
            assert_eq!(parsed.key_id(), token.key_id());
        }
        assert!(ApiKeyToken::generate().secret_hash() != ApiKeyToken::generate().secret_hash());
    }

    #[test]
    fn secret_matches_rejects_a_wrong_length_stored_hash() {
        let presented = [7u8; 32];
        assert!(secret_matches(&presented, &presented));
        // 288 exceeds 32 by 256, which truncates to zero as `u8`: a length check
        // folded into a `u8` would accept this stored hash on its first 32 bytes.
        let mut stored = vec![7u8; 288];
        assert!(!secret_matches(&stored, &presented));
        stored.truncate(31);
        assert!(!secret_matches(&stored, &presented));
        let mut other = presented;
        other[0] = 8;
        assert!(!secret_matches(&other, &presented));
    }

    #[test]
    fn debug_never_shows_the_secret() {
        let token = ApiKeyToken::generate();
        let shown = format!("{token:?}");
        let secret = token.expose().rsplit('_').next().unwrap();
        assert!(!shown.contains(secret));
        assert!(shown.contains(token.key_id()));
    }

    #[test]
    fn base32_follows_rfc_4648() {
        // RFC 4648 §10, lowercase and without padding.
        for (input, expected) in [
            ("", ""),
            ("f", "my"),
            ("fo", "mzxq"),
            ("foo", "mzxw6"),
            ("foob", "mzxw6yq"),
            ("fooba", "mzxw6ytb"),
            ("foobar", "mzxw6ytboi"),
        ] {
            assert_eq!(base32(input.as_bytes()), expected);
        }
    }

    #[test]
    fn malformed_keys_are_refused() {
        let good = ApiKeyToken::generate();
        let (id, secret) = good.expose()["tlv_".len()..].split_once('_').unwrap();
        for bad in [
            String::new(),
            "tlv_".to_owned(),
            format!("TLV_{id}_{secret}"),
            format!("tlv_{}_{secret}", id.to_uppercase()),
            format!("tlv_{id}{secret}"),
            format!("tlv_{id}_{secret}a"),
            format!("tlv_{}_{secret}", &id[1..]),
            format!("tlv_{id}_{}", &secret[1..]),
            format!("tlv_{id}_{}1", &secret[..51]),
            format!("xyz_{id}_{secret}"),
            format!(" tlv_{id}_{secret}"),
        ] {
            assert!(ApiKeyToken::parse(&bad).is_none());
        }
        // The last secret character carries 4 unused bits: only the spelling with them zero
        // parses, so one secret has exactly one accepted key.
        let last = secret.as_bytes()[51];
        let position = ALPHABET.iter().position(|&a| a == last).unwrap();
        let other = ALPHABET[position ^ 1] as char;
        assert!(ApiKeyToken::parse(&format!("tlv_{id}_{}{other}", &secret[..51])).is_none());
    }

    /// Spec §5.5: `admin` without a unit, or `recruiter`, `hiring_manager`, or `interviewer` in
    /// a unit. Every other stored combination is outside it, in both editions.
    #[test]
    fn only_the_grants_of_section_5_5_are_supported() {
        let unit = BusinessUnitId::new();
        let supported = |role, business_unit_id| {
            StoredGrant {
                role,
                business_unit_id,
            }
            .supported()
        };
        assert_eq!(
            supported(GrantRole::Admin, None),
            Some(ApiKeyGrant::OrganizationAdmin)
        );
        assert_eq!(supported(GrantRole::Admin, Some(unit)), None);
        for role in BusinessUnitRole::ALL {
            let expected = issuable(role).then_some(ApiKeyGrant::BusinessUnit {
                business_unit_id: unit,
                role,
            });
            assert_eq!(
                supported(GrantRole::Unit(role), Some(unit)),
                expected,
                "{role:?}"
            );
            assert_eq!(supported(GrantRole::Unit(role), None), None, "{role:?}");
        }
        assert!(!issuable(BusinessUnitRole::ClientReviewer));
        for grant in [
            ApiKeyGrant::OrganizationAdmin,
            ApiKeyGrant::BusinessUnit {
                business_unit_id: unit,
                role: BusinessUnitRole::Interviewer,
            },
        ] {
            assert_eq!(StoredGrant::from(grant).supported(), Some(grant));
        }
        for role in ["admin", "recruiter", "hiring_manager", "interviewer"] {
            assert_eq!(GrantRole::parse(role).unwrap().as_str(), role);
        }
        assert_eq!(
            GrantRole::parse("client_reviewer"),
            Some(GrantRole::Unit(BusinessUnitRole::ClientReviewer))
        );
        for role in ["owner", "member", "Admin", ""] {
            assert_eq!(GrantRole::parse(role), None, "{role}");
        }
    }

    #[test]
    fn only_owners_and_admins_manage_keys() {
        assert!(holds_key_management(OrgRole::Owner));
        assert!(holds_key_management(OrgRole::Admin));
        assert!(!holds_key_management(OrgRole::Member));
    }

    proptest! {
        /// Every 10- and 32-byte value has exactly one base32 spelling, and it decodes back.
        #[test]
        fn base32_round_trips(id in any::<[u8; 10]>(), secret in any::<[u8; 32]>()) {
            prop_assert_eq!(from_base32::<10>(&base32(&id)), Some(id));
            prop_assert_eq!(from_base32::<32>(&base32(&secret)), Some(secret));
            prop_assert_eq!(base32(&id).len(), KEY_ID_LEN);
            prop_assert_eq!(base32(&secret).len(), SECRET_LEN);
        }

        /// Arbitrary text never parses unless it has the key's exact shape.
        #[test]
        fn only_shaped_text_parses(text in "(tlv_)?[a-z2-7_A-Z0-9]{0,80}") {
            if ApiKeyToken::parse(&text).is_some() {
                prop_assert!(shaped(&text));
            }
        }
    }
}

/// Known answers of stored or sent digests: a change of the hash libraries must not change them.
#[cfg(test)]
mod known_answers {
    use super::*;

    #[test]
    fn the_secret_hash_is_fixed() {
        let key = ApiKeyToken {
            key_id: String::new(),
            secret: [3; SECRET_BYTES],
            encoded: String::new(),
        };
        assert_eq!(
            hex::encode(key.secret_hash()),
            "648aa5c579fb30f38af744d97d6ec840c7a91277a499a0d780f3e7314eca090b"
        );
    }
}
