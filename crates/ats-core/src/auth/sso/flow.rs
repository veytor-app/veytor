//! The system-scope OIDC flow operations exposed to public sign-in routes.

use std::time::Duration;

use jiff::Timestamp;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};

use super::{FlowCookie, RedirectPath};
use crate::ai::clock::{Clock, add};
use crate::auth::SessionSettings;
use crate::auth::sessions::{self, SessionPrincipal, SessionToken};
use crate::db::DbError;
use crate::ids::{OrganizationId, UserId};
use crate::repo::sso::{self, StoredConfiguration};
use crate::repo::{self, micros};
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// The browser cookie and the persisted flow have the same lifetime.
pub const FLOW_LIFETIME: Duration = Duration::from_secs(600);

/// A configuration resolved by a public sign-in request's organization slug.
#[derive(Debug)]
pub struct StartConfiguration {
    organization_id: OrganizationId,
    provider: StoredConfiguration,
}

/// Resolves an enabled OIDC configuration by its organization slug without looking up a user.
pub async fn start_configuration(
    pool: &PgPool,
    slug: &str,
) -> Result<Option<StartConfiguration>, DbError> {
    let mut tx = SystemTx::begin(pool).await?;
    let row = sqlx::query(
        "SELECT c.organization_id, c.issuer, c.client_id, c.client_secret_ciphertext,
                c.allowed_email_domains, c.enabled,
                (extract(epoch FROM c.updated_at) * 1000000)::bigint AS updated_at,
                c.updated_by
         FROM organizations o
         JOIN sso_oidc_configurations c ON c.organization_id = o.id
         WHERE o.slug = $1 AND c.enabled",
    )
    .bind(slug)
    .fetch_optional(tx.conn())
    .await?;
    tx.commit().await?;
    row.map(|row| {
        Ok(StartConfiguration {
            organization_id: OrganizationId::from_uuid(row.try_get("organization_id")?),
            provider: sso::stored(&row)?,
        })
    })
    .transpose()
}

impl StartConfiguration {
    pub fn organization_id(&self) -> OrganizationId {
        self.organization_id
    }

    pub fn provider(&self) -> &StoredConfiguration {
        &self.provider
    }

    /// Records a flow after discovery, only while the organization still has the selected
    /// provider enabled. Returns false if it changed or was removed during discovery.
    pub async fn begin(
        &self,
        pool: &PgPool,
        cookie: &FlowCookie,
        redirect: &RedirectPath,
        now: Timestamp,
    ) -> Result<bool, DbError> {
        let scope = TenantScope::new(self.organization_id);
        let mut tx = TenantTx::begin(pool, &scope).await?;
        let inserted = sqlx::query(
            "INSERT INTO sso_sign_in_flows
                (id, organization_id, lookup_key, redirect, created_at, expires_at, provider_binding)
             SELECT $2, c.organization_id, $3, $4, to_timestamp($5::float8 / 1000000),
                    to_timestamp($6::float8 / 1000000), $7
             FROM sso_oidc_configurations c
             WHERE c.organization_id = $1 AND c.enabled AND c.issuer = $8 AND c.client_id = $9",
        )
        .bind(self.organization_id.as_uuid())
        .bind(uuid::Uuid::new_v4())
        .bind(cookie.lookup_key().as_slice())
        .bind(redirect.as_str())
        .bind(micros(now))
        .bind(micros(add(now, FLOW_LIFETIME)))
        .bind(provider_binding(&self.provider).as_slice())
        .bind(&self.provider.issuer)
        .bind(&self.provider.client_id)
        .execute(tx.conn())
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(inserted == 1)
    }
}

/// Whether the callback consumed a live flow; an expired or used flow can still identify its
/// organization for the security log.
#[derive(Debug)]
pub enum SignInFlow {
    Invalid(Option<OrganizationId>),
    Consumed(ConsumedFlow),
}

impl SignInFlow {
    /// Verify the state and consume the matching flow before exchanging any authorization code.
    pub async fn consume(
        pool: &PgPool,
        cookie: &FlowCookie,
        state: &str,
        clock: &dyn Clock,
    ) -> Result<Self, DbError> {
        if !cookie.matches_state(state) {
            return Ok(Self::Invalid(None));
        }
        let lookup_key = cookie.lookup_key();
        let mut tx = SystemTx::begin_read_committed(pool).await?;
        let found = sqlx::query(
            "SELECT organization_id, redirect, provider_binding,
                    (extract(epoch FROM expires_at) * 1000000)::bigint AS expires_at, used_at IS NOT NULL AS used
             FROM sso_sign_in_flows WHERE lookup_key = $1 FOR UPDATE",
        )
        .bind(lookup_key.as_slice())
        .fetch_optional(tx.conn())
        .await?;
        let Some(row) = found else {
            return Ok(Self::Invalid(None));
        };

        let organization_id = OrganizationId::from_uuid(row.try_get("organization_id")?);
        let now = clock.now();
        if row.try_get::<bool, _>("used")? || row.try_get::<i64, _>("expires_at")? <= micros(now) {
            return Ok(Self::Invalid(Some(organization_id)));
        }
        sqlx::query(
            "UPDATE sso_sign_in_flows
             SET used_at = to_timestamp($3::float8 / 1000000)
             WHERE organization_id = $1 AND lookup_key = $2",
        )
        .bind(organization_id.as_uuid())
        .bind(lookup_key.as_slice())
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
        let flow = ConsumedFlow {
            organization_id,
            redirect: row.try_get("redirect")?,
            provider_binding: row.try_get("provider_binding")?,
        };
        tx.commit().await?;
        Ok(Self::Consumed(flow))
    }
}

/// A callback holding proof that its cookie and state identified and consumed one live flow.
#[derive(Debug)]
pub struct ConsumedFlow {
    organization_id: OrganizationId,
    redirect: String,
    provider_binding: Vec<u8>,
}

impl ConsumedFlow {
    pub fn organization_id(&self) -> OrganizationId {
        self.organization_id
    }

    pub fn redirect(&self) -> &str {
        &self.redirect
    }

    /// Read the original organization's current configuration if its issuer and client ID still
    /// match the flow and SSO remains enabled.
    pub async fn configuration(
        &self,
        pool: &PgPool,
    ) -> Result<Option<StoredConfiguration>, DbError> {
        let scope = TenantScope::new(self.organization_id);
        let mut tx = TenantTx::begin(pool, &scope).await?;
        let configuration = sso::get(&mut tx).await?;
        tx.commit().await?;
        Ok(configuration
            .filter(|value| value.enabled && self.provider_binding == provider_binding(value)))
    }

    /// Issue a session only for an existing active account in the flow's organization.
    /// An existing browser session in that organization is ended in the same transaction.
    pub async fn sign_in(
        self,
        pool: &PgPool,
        email: &str,
        browser_session: Option<&SessionToken>,
        clock: &dyn Clock,
        settings: &SessionSettings,
    ) -> Result<Option<(UserId, SessionToken)>, DbError> {
        let previous = match browser_session {
            Some(token) => sessions::resolve(pool, token, clock.now())
                .await?
                .map(|(session, _staff)| session),
            None => None,
        };
        let scope = TenantScope::new(self.organization_id);
        if let Some(previous) = previous
            .as_ref()
            .filter(|previous| *previous.scope() != scope)
        {
            // Check the new account before ending the old one, then release the tenant
            // connection before opening the previous credential's tenant.
            let mut tx = TenantTx::begin(pool, &scope).await?;
            if active_account(&mut tx, email, false).await?.is_none() {
                return Ok(None);
            }
            tx.commit().await?;
            let mut previous_tx = TenantTx::begin(pool, previous.scope()).await?;
            repo::authorization::lock_user(&mut previous_tx, previous.user_id()).await?;
            repo::sessions::revoke(&mut previous_tx, previous.session_id(), clock.now()).await?;
            previous_tx.commit().await?;
        }

        let mut tx = TenantTx::begin_read_committed(pool, &scope).await?;
        let previous = previous.filter(|previous| *previous.scope() == scope);
        let previous_session = previous.as_ref().map(SessionPrincipal::session_id);
        if let Some(previous) = &previous {
            repo::authorization::lock_user(&mut tx, previous.user_id()).await?;
        }
        if !repo::organizations::key_share(&mut tx).await? {
            return Ok(None);
        }
        let Some(user_id) = active_account(&mut tx, email, true).await? else {
            return Ok(None);
        };
        let now = clock.now();
        if let Some(previous_session) = previous_session {
            repo::sessions::revoke(&mut tx, previous_session, now).await?;
        }
        let (token, _) = sessions::issue(&mut tx, user_id, now, settings, None).await?;
        tx.commit().await?;
        Ok(Some((user_id, token)))
    }
}

async fn active_account(
    tx: &mut TenantTx,
    email: &str,
    lock: bool,
) -> Result<Option<UserId>, DbError> {
    let organization_id = tx.organization_id();
    let query =
        "SELECT id FROM users WHERE organization_id = $1 AND email = $2 AND status = 'active'";
    let sql = if lock {
        format!("{query} FOR NO KEY UPDATE")
    } else {
        query.to_owned()
    };
    let id = sqlx::query_scalar::<_, uuid::Uuid>(&sql)
        .bind(organization_id.as_uuid())
        .bind(email)
        .fetch_optional(tx.conn())
        .await?;
    Ok(id.map(UserId::from_uuid))
}

fn provider_binding(configuration: &StoredConfiguration) -> [u8; 32] {
    binding_of(&configuration.issuer, &configuration.client_id)
}

fn binding_of(issuer: &str, client_id: &str) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"veytor-sso-provider\0");
    hash.update(issuer.as_bytes());
    hash.update(b"\0");
    hash.update(client_id.as_bytes());
    hash.finalize().into()
}

/// Known answers of stored or sent digests: a change of the hash libraries must not change them.
#[cfg(test)]
mod known_answers {
    use super::*;

    #[test]
    fn the_provider_binding_is_fixed() {
        assert_eq!(
            hex::encode(binding_of("https://idp.example.com", "client")),
            "ea6ec9a2cab5ba48945a8aeb673bc8baacead95c52e8052d06f4cfa01319a952"
        );
    }
}
