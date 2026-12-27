//! Consent notice minimums (ADR 0012 section 5, ATS-007 C5).
//!
//! The minimum notice version a grant must carry is a property of a country and a purpose. It
//! lives in the `consent_notice_minimums` reference table: each process upserts its Country
//! Pack's values at startup, with `GREATEST`, so a minimum only ever rises.
//! [`country_min_notice_versions`] is the one Rust definition: the greater of the table's value
//! for a country and this process's pack. [`effective_min_notice_versions`] applies it to a
//! unit's country. It equals the SQL predicate
//! `talvoro_consent_active`
//! (migration `20261228000100_consent_notice_minimums.sql`), which reads the table alone
//! because every process writes its pack before it serves.

use std::collections::BTreeMap;

use sqlx::PgPool;

use crate::country_packs::{CountryCode, CountryPackRegistry, Purpose};
use crate::db::DbError;
use crate::ids::BusinessUnitId;
use crate::repo;
use crate::tenancy::TenantTx;

/// The minimum notice version of `purpose` for `country`, as this build's Country Pack states
/// it. A pack that states none accepts every version from 1.
pub fn pack_min_notice_version(country: CountryCode, purpose: Purpose) -> u32 {
    CountryPackRegistry::privacy_profile(country)
        .min_valid_notice_version
        .get(&purpose)
        .copied()
        .unwrap_or(1)
}

/// One entry per country and purpose of this build's packs: what a process installs at startup.
pub fn country_pack_minimums() -> Vec<(CountryCode, Purpose, u32)> {
    CountryCode::all()
        .flat_map(|country| {
            Purpose::ALL
                .map(move |purpose| (country, purpose, pack_min_notice_version(country, purpose)))
        })
        .collect()
}

const INSTALL: &str = "\
INSERT INTO consent_notice_minimums (country_code, purpose, min_version)
SELECT * FROM unnest($1::text[], $2::text[], $3::int[])
ON CONFLICT (country_code, purpose)
DO UPDATE SET min_version = GREATEST(consent_notice_minimums.min_version, EXCLUDED.min_version)";

/// Raises the rows of `minimums` in the table, in one transaction, and never lowers one: the
/// merge is monotonic and commutes, so processes may start in any order and no lock is needed.
/// The table carries no tenant data, so this runs on the plain pool, not in a `TenantTx`.
pub async fn install_notice_minimums(
    pool: &PgPool,
    minimums: &[(CountryCode, Purpose, u32)],
) -> Result<(), DbError> {
    let countries: Vec<String> = minimums
        .iter()
        .map(|(country, _, _)| country.as_str().to_owned())
        .collect();
    let purposes: Vec<String> = minimums
        .iter()
        .map(|(_, purpose, _)| purpose.as_str().to_owned())
        .collect();
    let versions: Vec<i32> = minimums
        .iter()
        .map(|(_, _, version)| i32::try_from(*version).unwrap_or(i32::MAX))
        .collect();
    let mut tx = pool.begin().await?;
    sqlx::query(INSTALL)
        .bind(&countries)
        .bind(&purposes)
        .bind(&versions)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// [`install_notice_minimums`] with this build's Country Pack values: the startup step of the
/// API and of the worker.
pub async fn install_country_pack_minimums(pool: &PgPool) -> Result<(), DbError> {
    install_notice_minimums(pool, &country_pack_minimums()).await
}

const STORED: &str = "\
SELECT purpose, min_version FROM consent_notice_minimums WHERE country_code = $1";

/// The minimum notice version in force for each purpose in `country`: the greater of the stored
/// value and the value of this process's Country Pack (ADR 0012 section 5). One query.
pub async fn country_min_notice_versions(
    tx: &mut TenantTx,
    country: CountryCode,
) -> Result<BTreeMap<Purpose, u32>, DbError> {
    let stored: Vec<(String, i32)> = sqlx::query_as(STORED)
        .bind(country.as_str())
        .fetch_all(tx.conn())
        .await?;
    Ok(Purpose::ALL
        .into_iter()
        .map(|purpose| {
            let stored = stored
                .iter()
                .find(|(name, _)| name == purpose.as_str())
                .and_then(|(_, version)| u32::try_from(*version).ok())
                .unwrap_or(0);
            (
                purpose,
                pack_min_notice_version(country, purpose).max(stored),
            )
        })
        .collect())
}

/// The minimum notice version in force for `purpose` in `unit`, from
/// [`country_min_notice_versions`] for the unit's country. A unit of another organization is
/// not found, so the answer is 1, the lowest version a notice can have.
pub async fn effective_min_notice_version(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    purpose: Purpose,
) -> Result<u32, DbError> {
    Ok(effective_min_notice_versions(tx, unit, &[purpose]).await?[0])
}

/// [`effective_min_notice_version`] of each of `purposes`, in their order.
pub async fn effective_min_notice_versions(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    purposes: &[Purpose],
) -> Result<Vec<u32>, DbError> {
    let Some(unit_row) = repo::business_units::get(tx, unit).await? else {
        return Ok(vec![1; purposes.len()]);
    };
    let country = CountryCode::parse(&unit_row.country_code)
        .ok_or_else(|| DbError::Query("a business unit holds an unknown country code".into()))?;
    let minimums = country_min_notice_versions(tx, country).await?;
    Ok(purposes
        .iter()
        .map(|purpose| minimums.get(purpose).copied().unwrap_or(1))
        .collect())
}
