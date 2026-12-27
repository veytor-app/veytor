//! Which channel can reach the candidate of an application (async screening spec §7.2): the
//! pack's channels in order, each with the four checks, and only as much about another unit as
//! the caller may learn.

use std::collections::BTreeSet;

use uuid::Uuid;

use super::ChannelKind;
use super::accounts::AccountStatus;
use super::hash_key::HashKey;
use crate::candidates::identity::{normalize_email, normalize_phone};
use crate::country_packs::{CountryCode, CountryPackRegistry};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, ChannelAccountId};
use crate::repo;
use crate::tenancy::TenantTx;

/// Where the caller may see: the whole organization, or only its units.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallerScope {
    Organization,
    Units(BTreeSet<BusinessUnitId>),
}

/// Why a channel cannot be used, as the caller may learn it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unavailable {
    NotConfigured,
    NoAddress,
    Suppressed,
    AddressBusy,
    /// Anything about another unit that the caller may not learn.
    Unavailable,
}

impl Unavailable {
    /// The served name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotConfigured => "not_configured",
            Self::NoAddress => "no_address",
            Self::Suppressed => "suppressed",
            Self::AddressBusy => "address_busy",
            Self::Unavailable => "unavailable",
        }
    }
}

/// A channel a session can start on. It holds the candidate's address: no `Debug`.
pub struct Target {
    /// `None` for `email`.
    pub account: Option<ChannelAccountId>,
    pub address: String,
    pub address_hash: [u8; 32],
}

/// One channel of the job's pack.
pub struct Route {
    pub channel: ChannelKind,
    pub target: Result<Target, Unavailable>,
}

impl Route {
    pub fn unavailable(&self) -> Option<Unavailable> {
        self.target.as_ref().err().copied()
    }
}

#[derive(Debug, thiserror::Error)]
#[error("jobs.location_country_code holds a value this build does not know")]
struct UnknownCountry;

/// The channels of the pack of the application's job, in the pack's order; `None` when the unit
/// has no such application. A channel is configured only when this process has an adapter for it
/// (`served`), the screening key, and, for a phone channel, an active account. While the
/// candidate's erasure is scheduled, no channel can be used (§6.2).
pub async fn channels(
    tx: &mut TenantTx,
    key: Option<&HashKey>,
    unit: BusinessUnitId,
    application: Uuid,
    scope: &CallerScope,
    served: &[ChannelKind],
) -> Result<Option<Vec<Route>>, DbError> {
    let Some(row) = repo::messaging_sessions::routed_application(tx, unit, application).await?
    else {
        return Ok(None);
    };
    let country = CountryCode::parse(&row.country_code)
        .ok_or_else(|| DbError::Query(Box::new(UnknownCountry)))?;
    let accounts = repo::messaging_accounts::list(tx).await?;
    let erasure_scheduled = repo::privacy_requests::erasure_scheduled(
        tx,
        unit,
        CandidateId::from_uuid(row.candidate_id),
    )
    .await?;
    let mut routes = Vec::new();
    for &channel in CountryPackRegistry::for_country(country).screening_channels(country) {
        let account = accounts
            .iter()
            .find(|account| account.kind == channel && account.status == AccountStatus::Active)
            .map(|account| account.id);
        let configured = match channel {
            ChannelKind::Email => true,
            ChannelKind::Whatsapp | ChannelKind::Sms => account.is_some(),
        } && served.contains(&channel);
        let address = match channel {
            ChannelKind::Email => row.email.as_deref().and_then(normalize_email),
            ChannelKind::Whatsapp | ChannelKind::Sms => row
                .phone
                .as_deref()
                .and_then(|phone| normalize_phone(phone, Some(country)).ok()),
        };
        let target = match (key.filter(|_| configured), address) {
            (None, _) => Err(Unavailable::NotConfigured),
            (_, None) => Err(Unavailable::NoAddress),
            (Some(key), Some(address)) => {
                let address_hash = key.address_digest(tx.organization_id(), channel, &address);
                let target = Target {
                    account,
                    address,
                    address_hash,
                };
                check_address(tx, scope, channel, application, target).await?
            }
        };
        let target = if erasure_scheduled {
            Err(Unavailable::Unavailable)
        } else {
            target
        };
        routes.push(Route { channel, target });
    }
    Ok(Some(routes))
}

/// The two checks of an address: the opt-out list, then another application's open session.
pub(super) async fn check_address(
    tx: &mut TenantTx,
    scope: &CallerScope,
    channel: ChannelKind,
    application: Uuid,
    target: Target,
) -> Result<Result<Target, Unavailable>, DbError> {
    if let Some(unit) =
        repo::messaging_sessions::suppression(tx, channel, &target.address_hash).await?
    {
        let covered = match scope {
            CallerScope::Organization => true,
            CallerScope::Units(units) => unit.is_some_and(|unit| units.contains(&unit)),
        };
        return Ok(Err(if covered {
            Unavailable::Suppressed
        } else {
            Unavailable::Unavailable
        }));
    }
    if let Some(account) = target.account
        && repo::messaging_sessions::address_in_use(tx, account, &target.address_hash, application)
            .await?
    {
        return Ok(Err(match scope {
            CallerScope::Organization => Unavailable::AddressBusy,
            CallerScope::Units(_) => Unavailable::Unavailable,
        }));
    }
    Ok(Ok(target))
}
