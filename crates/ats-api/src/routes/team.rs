//! What the invitation and user routes share (spec §5.4, §7.5, §9.1): membership bodies, and
//! the checks of a requested set of memberships.
//!
//! Every route checks in the same order, so that a request never learns more than its caller may:
//!
//! 1. every ID in the path and the body is resolved in the caller's organization: an ID of
//!    another organization, or none at all, is `404 not-found`, whatever the caller's role;
//! 2. the permission (`403 forbidden`);
//! 3. the license: a role it does not grant (`client_reviewer` without `white_label_rpo`, so
//!    always in the Community build) is `403 enterprise-feature`;
//! 4. validation (`422 validation-failed`);
//! 5. the organization's invariants (`409 conflict`).

use std::collections::{BTreeMap, HashMap, HashSet};

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::{BusinessUnitRole, NotGrantable};
use ats_core::auth::team::{Actor, CallerError};
use ats_core::db::DbError;
use ats_core::ids::{ApiKeyId, BusinessUnitId, UserId};
use ats_core::repo;
use ats_core::repo::business_units::BusinessUnit;
use ats_core::tenancy::TenantTx;
use serde::{Deserialize, Serialize};
use tracing::field::{DisplayValue, display};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{ApiError, FieldError};
use crate::routes::auth::BusinessUnitRoleName;
use crate::routes::roles::{unit_role, unit_role_name};

/// One business unit role in one unit.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MembershipBody {
    #[schema(value_type = String, format = "uuid")]
    pub business_unit_id: Uuid,
    /// `client_reviewer` is Enterprise only, and only in an external-client unit, where the
    /// Enterprise build masks the PII it reads.
    pub role: BusinessUnitRoleName,
}

/// Memberships as the API shows them, by unit ID.
pub fn membership_bodies(
    memberships: &BTreeMap<BusinessUnitId, BusinessUnitRole>,
) -> Vec<MembershipBody> {
    memberships
        .iter()
        .map(|(unit, role)| MembershipBody {
            business_unit_id: unit.as_uuid(),
            role: unit_role_name(*role),
        })
        .collect()
}

/// Requested memberships whose units all belong to the caller's organization.
pub struct ResolvedMemberships {
    /// In request order, with each unit as stored.
    items: Vec<(BusinessUnit, BusinessUnitRole)>,
}

/// The most business unit roles one request may carry (spec §7.5, bounded work under the
/// locks): the OpenAPI document states it as `maxItems`.
pub const MAX_MEMBERSHIPS: usize = 100;

/// Checks the size and shape of a requested membership list before any transaction, with no
/// lock (ADR 0007 §2 step 1): at most [`MAX_MEMBERSHIPS`] entries and no unit twice, else
/// `422`. `pointer` is the JSON Pointer of the list in the request body.
pub fn check_membership_list(requested: &[MembershipBody], pointer: &str) -> Result<(), ApiError> {
    if requested.len() > MAX_MEMBERSHIPS {
        return Err(ApiError::Validation(vec![FieldError::with_code(
            pointer,
            "memberships.too_many",
            format!("A request carries at most {MAX_MEMBERSHIPS} business unit roles."),
        )]));
    }
    let mut seen = HashSet::with_capacity(requested.len());
    let duplicates: Vec<FieldError> = requested
        .iter()
        .enumerate()
        .filter(|(_, membership)| !seen.insert(membership.business_unit_id))
        .map(|(index, _)| {
            FieldError::with_code(
                format!("{pointer}/{index}/business_unit_id"),
                "memberships.duplicate_unit",
                "A person has one role per business unit; this unit is listed twice.",
            )
        })
        .collect();
    if duplicates.is_empty() {
        Ok(())
    } else {
        Err(ApiError::Validation(duplicates))
    }
}

/// Step 1: loads the units of every requested membership in the caller's organization with one
/// query, whatever the length of the list. A unit of another organization, or an unknown one,
/// is `404`.
pub async fn resolve_memberships(
    tx: &mut TenantTx,
    requested: &[MembershipBody],
) -> Result<ResolvedMemberships, ApiError> {
    let ids: Vec<BusinessUnitId> = requested
        .iter()
        .map(|membership| BusinessUnitId::from_uuid(membership.business_unit_id))
        .collect();
    let units: HashMap<BusinessUnitId, BusinessUnit> = repo::business_units::get_many(tx, &ids)
        .await?
        .into_iter()
        .map(|unit| (unit.id, unit))
        .collect();
    let mut items = Vec::with_capacity(requested.len());
    for (membership, id) in requested.iter().zip(ids) {
        let unit = units.get(&id).cloned().ok_or(ApiError::NotFound)?;
        items.push((unit, unit_role(membership.role)));
    }
    Ok(ResolvedMemberships { items })
}

impl ResolvedMemberships {
    /// Whether the requested set is exactly `held`. The list names no unit twice
    /// ([`check_membership_list`]).
    pub fn requests(&self, held: &BTreeMap<BusinessUnitId, BusinessUnitRole>) -> bool {
        self.items.len() == held.len()
            && self
                .items
                .iter()
                .all(|(unit, role)| held.get(&unit.id) == Some(role))
    }

    /// Step 3: every role being granted must be one the license grants (spec §6.5, see
    /// [`BusinessUnitRole::grantable_in`]). A pair of `held`, the memberships already stored, is
    /// not a new grant. A role refused only because of its unit is left to step 4.
    pub fn check_license(
        &self,
        white_label_rpo: bool,
        held: &BTreeMap<BusinessUnitId, BusinessUnitRole>,
    ) -> Result<(), ApiError> {
        let enterprise_only = self.items.iter().any(|(unit, role)| {
            held.get(&unit.id) != Some(role)
                && role.grantable_in(white_label_rpo, unit.is_external_client)
                    == Err(NotGrantable::EnterpriseOnly)
        });
        if enterprise_only {
            Err(ApiError::EnterpriseFeature)
        } else {
            Ok(())
        }
    }

    /// Step 4: only `member` users have memberships, one per unit, never in an archived unit,
    /// and each with a role that fits its unit: `client_reviewer` only in an
    /// external-client unit ([`BusinessUnitRole::grantable_in`]). `pointer` is the JSON Pointer
    /// of the membership array in the request body.
    pub fn validate(
        self,
        org_role: OrgRole,
        pointer: &str,
    ) -> Result<BTreeMap<BusinessUnitId, BusinessUnitRole>, Vec<FieldError>> {
        let mut errors = Vec::new();
        if org_role != OrgRole::Member && !self.items.is_empty() {
            errors.push(FieldError::with_code(
                pointer,
                "memberships.not_member",
                "Owners and admins act in every business unit and have no memberships.",
            ));
            return Err(errors);
        }
        let mut memberships = BTreeMap::new();
        for (index, (unit, role)) in self.items.into_iter().enumerate() {
            let at = format!("{pointer}/{index}");
            if memberships.contains_key(&unit.id) {
                errors.push(FieldError::with_code(
                    format!("{at}/business_unit_id"),
                    "memberships.duplicate_unit",
                    "A person has one role per business unit; this unit is listed twice.",
                ));
                continue;
            }
            if unit.is_archived() {
                errors.push(FieldError::with_code(
                    format!("{at}/business_unit_id"),
                    "memberships.archived_unit",
                    "The business unit is archived and takes no new memberships.",
                ));
            }
            // A held reviewer pair sent again is judged on its unit alone.
            if role.grantable_in(true, unit.is_external_client)
                == Err(NotGrantable::NotExternalClient)
            {
                errors.push(FieldError::with_code(
                    format!("{at}/role"),
                    "memberships.client_reviewer_not_external",
                    "Client reviewers exist only in external-client business units.",
                ));
            }
            memberships.insert(unit.id, role);
        }
        if errors.is_empty() {
            Ok(memberships)
        } else {
            Err(errors)
        }
    }
}

/// A `validation-failed` error for one field, with the stable code `<field>.<reason>`.
pub fn invalid_field(
    pointer: &str,
    field: &str,
    reason: ats_core::auth::validate::Invalid,
    message: &str,
) -> FieldError {
    FieldError::with_code(
        pointer,
        format!("{field}.{}", reason.code()),
        format!("{message} {reason}."),
    )
}

/// A path ID that is not a UUID names nothing: `404`, like an ID of another organization.
pub fn path_id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|_| ApiError::NotFound)
}

/// The conflict of a request that lost against another write of the same address or invitation.
pub const OVERLAP: &str =
    "Another request for this address or invitation committed first; repeat the operation.";

/// Maps a failed guarded step to its answer: a lost credential is `401`, a lock that was not
/// granted in time is the retryable `503`.
pub fn caller_error(error: CallerError, lock_timeout: std::time::Duration) -> ApiError {
    match error {
        CallerError::Unauthenticated => ApiError::Unauthenticated,
        CallerError::Db(error) => database_error(error, lock_timeout),
    }
}

/// `503` with `Retry-After` for a lock timeout (ADR 0007 §1); anything else as usual.
pub fn database_error(error: DbError, lock_timeout: std::time::Duration) -> ApiError {
    match error {
        DbError::LockTimeout => ApiError::lock_timeout(lock_timeout),
        other => other.into(),
    }
}

/// Ends a guarded write's transaction with its `outcome`: commits a success and rolls back a
/// refusal. Both are awaited, so no lock of the write outlives it. A dropped transaction only
/// queues its `ROLLBACK`, and the key's use, recorded after the answer is decided, skips a
/// row that is still locked. A failed rollback is logged and the refusal stands.
pub async fn end_guarded<T>(
    tx: TenantTx,
    outcome: Result<T, ApiError>,
    lock_timeout: std::time::Duration,
) -> Result<T, ApiError> {
    finish_guarded(tx, outcome, |error| database_error(error, lock_timeout)).await
}

/// As for a guarded write, but report an unacknowledged commit separately from a lock timeout.
pub async fn end_guarded_write<T>(
    tx: TenantTx,
    outcome: Result<T, ApiError>,
    lock_timeout: std::time::Duration,
) -> Result<T, ApiError> {
    finish_guarded(tx, outcome, |error| match error {
        DbError::LockTimeout => ApiError::lock_timeout(lock_timeout),
        other => ApiError::commit_failed(other),
    })
    .await
}

async fn finish_guarded<T>(
    tx: TenantTx,
    outcome: Result<T, ApiError>,
    commit_error: impl FnOnce(DbError) -> ApiError,
) -> Result<T, ApiError> {
    match outcome {
        Ok(value) => {
            tx.commit().await.map_err(commit_error)?;
            Ok(value)
        }
        Err(refusal) => {
            if let Err(error) = tx.rollback().await {
                tracing::warn!(
                    error = ?crate::safe_cause::of(&error),
                    "a refused write's transaction was not rolled back"
                );
            }
            Err(refusal)
        }
    }
}

/// Whether the request's credential was accepted by the time `result` was produced, so its use
/// (or its session's activity) is recorded: a refusal that comes after the credential check
/// still counts, a refused body included, a `401`, a lock timeout, and a failure of the server
/// or of the email provider do not (ADR 0007 §1).
///
/// A handler that records from its result therefore takes its body as
/// `Result<ApiJson<T>, ApiError>` and opens it inside that result: as a plain `ApiJson<T>`
/// argument, a refusal would end the request before anything is recorded.
pub fn credential_accepted<T>(result: &Result<T, ApiError>) -> bool {
    match result {
        Ok(_) => true,
        Err(error) => matches!(
            error,
            ApiError::Forbidden
                | ApiError::NotFound
                | ApiError::Conflict { .. }
                | ApiError::UserAccessChanged
                | ApiError::SsoConfigurationChanged
                | ApiError::Validation(_)
                | ApiError::EnterpriseFeature
                | ApiError::MalformedRequest
                | ApiError::PayloadTooLarge
                | ApiError::UnsupportedMediaType
        ),
    }
}

/// The actor of a security event, as the fields it carries (spec §4, §7.5): a user session
/// names `user_id`, and a request an API key authenticates names `api_key_id` and no user, never
/// the key's creator.
pub struct ActorFields {
    pub user_id: Option<DisplayValue<UserId>>,
    pub api_key_id: Option<DisplayValue<ApiKeyId>>,
}

pub fn actor_fields(actor: Actor) -> ActorFields {
    match actor {
        Actor::User(id) => ActorFields {
            user_id: Some(display(id)),
            api_key_id: None,
        },
        Actor::ApiKey(id) => ActorFields {
            user_id: None,
            api_key_id: Some(display(id)),
        },
    }
}
