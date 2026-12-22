//! The first organization (spec §7.10, Board answer 1A).
//!
//! `ats-api bootstrap` validates every input before it writes, hashes the owner's password, and
//! then creates the organization, one business unit named after it in its country with the
//! country's defaults, and the active owner in one system-scope transaction. A taken slug writes
//! nothing.

use std::sync::Arc;

use jiff::Timestamp;
use sqlx::PgPool;

use crate::auth::password::PasswordHasher;
use crate::auth::validate::{self, Invalid};
use crate::auth::{OrgRole, UserStatus};
use crate::country_packs::{CountryCode, CountryPackRegistry};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, OrganizationId, UserId};
use crate::repo::micros;
use crate::secret::Secret;
use crate::tenancy::SystemTx;

/// The command's input, as given.
#[derive(Debug)]
pub struct BootstrapInput {
    pub org_slug: String,
    pub org_name: String,
    pub country: String,
    pub owner_email: String,
    pub owner_name: String,
    pub password: Secret<String>,
}

/// Why nothing was written. `Display` names the field and never shows its value.
#[derive(Debug, thiserror::Error)]
pub enum BootstrapError {
    #[error("{field} {reason}")]
    Invalid {
        /// The command-line option or input that is wrong, such as `--org-slug`.
        field: &'static str,
        reason: Invalid,
    },
    #[error("--org-slug is already taken")]
    SlugTaken,
    /// The slug belongs to an organization with another ID than the one asked for.
    #[error("--org-slug is already taken")]
    SlugTakenByAnotherId,
    #[error("--org-id is already taken")]
    OrgIdTaken,
    #[error("the password could not be hashed")]
    Hashing,
    #[error(transparent)]
    Database(#[from] DbError),
}

impl From<sqlx::Error> for BootstrapError {
    fn from(err: sqlx::Error) -> Self {
        Self::Database(err.into())
    }
}

/// What was created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bootstrapped {
    pub organization_id: OrganizationId,
    pub slug: String,
    pub business_unit_id: BusinessUnitId,
    pub owner_id: UserId,
}

/// Validated input.
struct Valid {
    slug: String,
    org_name: String,
    country: CountryCode,
    owner_email: String,
    owner_name: String,
}

fn validate(input: &BootstrapInput) -> Result<Valid, BootstrapError> {
    let field = |field: &'static str| move |reason| BootstrapError::Invalid { field, reason };
    let slug = validate::slug(&input.org_slug).map_err(field("--org-slug"))?;
    let org_name = validate::name(&input.org_name).map_err(field("--org-name"))?;
    let country = CountryCode::parse(&input.country).ok_or(BootstrapError::Invalid {
        field: "--country",
        reason: Invalid("must be an assigned ISO 3166-1 alpha-2 code in uppercase"),
    })?;
    let owner_email = validate::email(&input.owner_email).map_err(field("--owner-email"))?;
    let owner_name = validate::name(&input.owner_name).map_err(field("--owner-name"))?;
    validate::new_password(input.password.expose(), &owner_email)
        .map_err(field("the password (standard input)"))?;
    Ok(Valid {
        slug,
        org_name,
        country,
        owner_email,
        owner_name,
    })
}

const INSERT_ORGANIZATION: &str = "\
INSERT INTO organizations (id, slug, name, created_at)
VALUES ($1, $2, $3, to_timestamp($4::float8 / 1000000))
ON CONFLICT DO NOTHING
RETURNING id";

const ORGANIZATION_ID_OF_SLUG: &str = "SELECT id FROM organizations WHERE slug = $1";

const INSERT_BUSINESS_UNIT: &str = "\
INSERT INTO business_units (
    id, organization_id, name, country_code, currency_code, distance_unit, created_at
) VALUES ($1, $2, $3, $4, $5, $6, to_timestamp($7::float8 / 1000000))";

const INSERT_OWNER: &str = "\
INSERT INTO users (
    id, organization_id, email, display_name, password_hash, org_role, status, created_at
) VALUES ($1, $2, $3, $4, $5, $6, $7, to_timestamp($8::float8 / 1000000))";

/// System scope: validates `input`, then creates the organization, its business unit, and its
/// active owner in one transaction at `now`.
pub async fn bootstrap(
    pool: &PgPool,
    passwords: Arc<dyn PasswordHasher>,
    input: BootstrapInput,
    now: Timestamp,
) -> Result<Bootstrapped, BootstrapError> {
    bootstrap_with_id(pool, passwords, input, None, now).await
}

/// [`bootstrap`], creating the organization with `requested_id` when one is given, such as the
/// organization a license was issued for.
pub async fn bootstrap_with_id(
    pool: &PgPool,
    passwords: Arc<dyn PasswordHasher>,
    input: BootstrapInput,
    requested_id: Option<OrganizationId>,
    now: Timestamp,
) -> Result<Bootstrapped, BootstrapError> {
    let valid = validate(&input)?;
    let password = input.password;
    let password_hash = tokio::task::spawn_blocking(move || passwords.hash(password.expose()))
        .await
        .map_err(|_| BootstrapError::Hashing)?
        .map_err(|_| BootstrapError::Hashing)?;

    let organization_id = requested_id.unwrap_or_else(OrganizationId::new);
    let business_unit_id = BusinessUnitId::new();
    let owner_id = UserId::new();
    let defaults = CountryPackRegistry::for_country(valid.country).defaults(valid.country);
    let mut tx = SystemTx::begin(pool).await?;
    let inserted: Option<uuid::Uuid> = sqlx::query_scalar(INSERT_ORGANIZATION)
        .bind(organization_id.as_uuid())
        .bind(&valid.slug)
        .bind(&valid.org_name)
        .bind(micros(now))
        .fetch_optional(tx.conn())
        .await?;
    if inserted.is_none() {
        let holder: Option<uuid::Uuid> = sqlx::query_scalar(ORGANIZATION_ID_OF_SLUG)
            .bind(&valid.slug)
            .fetch_optional(tx.conn())
            .await?;
        // Dropping the transaction rolls it back: nothing was written.
        return Err(match (holder, requested_id) {
            (None, _) => BootstrapError::OrgIdTaken,
            (Some(holder), Some(id)) if holder != id.as_uuid() => {
                BootstrapError::SlugTakenByAnotherId
            }
            (Some(_), _) => BootstrapError::SlugTaken,
        });
    }
    sqlx::query(INSERT_BUSINESS_UNIT)
        .bind(business_unit_id.as_uuid())
        .bind(organization_id.as_uuid())
        .bind(&valid.org_name)
        .bind(valid.country.as_str())
        .bind(defaults.currency_code)
        .bind(defaults.distance_unit.as_str())
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    sqlx::query(INSERT_OWNER)
        .bind(owner_id.as_uuid())
        .bind(organization_id.as_uuid())
        .bind(&valid.owner_email)
        .bind(&valid.owner_name)
        .bind(&password_hash)
        .bind(OrgRole::Owner.as_str())
        .bind(UserStatus::Active.as_str())
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    Ok(Bootstrapped {
        organization_id,
        slug: valid.slug,
        business_unit_id,
        owner_id,
    })
}
