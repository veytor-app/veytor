//! Interviewer pools (spec §5.3, §5.4, §7.3): their rules, their writes, and who of their
//! members can be booked.

use std::collections::{BTreeSet, HashMap};

use jiff::Timestamp;
use serde_json::{Value, json};

use crate::auth::OrgRole;
use crate::auth::permissions::{MATRIX, Permission, UnitPermission};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, InterviewerPoolId, UserId};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject, TraceId};
use crate::repo;
use crate::tenancy::TenantTx;

pub const MAX_NAME_CHARS: usize = 80;
pub const MAX_MEMBERS: usize = 20;

/// How a pool picks the interviewer of a booking (spec §7.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Allocation {
    RoundRobin,
    LeastBusy,
}

impl Allocation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RoundRobin => "round_robin",
            Self::LeastBusy => "least_busy",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [Self::RoundRobin, Self::LeastBusy]
            .into_iter()
            .find(|allocation| allocation.as_str() == value)
    }
}

/// Whether a member can be booked, and if not, the first reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Eligibility {
    Eligible,
    NotConnected,
    NeedsReconnect,
    NoPreferences,
    /// Lost `interviews.feedback.write` in the unit, or deactivated.
    NoAccess,
}

/// What is known about one user as an interviewer of one unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interviewer {
    pub user_id: UserId,
    /// Personal data: never log it.
    pub display_name: String,
    /// Active, and holds `interviews.feedback.write` in the unit.
    pub has_access: bool,
    /// The connection's `status`, when there is one.
    pub connection_status: Option<String>,
    pub has_preferences: bool,
}

impl Interviewer {
    pub fn eligibility(&self) -> Eligibility {
        if !self.has_access {
            return Eligibility::NoAccess;
        }
        match self.connection_status.as_deref() {
            None => Eligibility::NotConnected,
            Some("active") if self.has_preferences => Eligibility::Eligible,
            Some("active") => Eligibility::NoPreferences,
            Some(_) => Eligibility::NeedsReconnect,
        }
    }
}

/// The organization roles and the unit roles that hold `interviews.feedback.write`.
pub(crate) fn interviewer_roles() -> (Vec<&'static str>, Vec<&'static str>) {
    let row = MATRIX
        .iter()
        .find(|row| {
            row.permission == Permission::BusinessUnit(UnitPermission::InterviewsFeedbackWrite)
        })
        .expect("every permission has a matrix row");
    let organization = row
        .organization_roles
        .iter()
        .map(|role| match role {
            OrgRole::Owner => "owner",
            OrgRole::Admin => "admin",
            OrgRole::Member => "member",
        })
        .collect();
    let unit = row
        .business_unit_roles
        .iter()
        .map(|role| role.as_str())
        .collect();
    (organization, unit)
}

/// A stored pool without its members. No `Debug`: the name is staff free text.
#[derive(Clone, PartialEq, Eq)]
pub struct PoolRecord {
    pub id: InterviewerPoolId,
    pub name: String,
    pub allocation: Allocation,
    pub round_robin_cursor: Option<UserId>,
    pub archived_at: Option<Timestamp>,
    /// `{ kind: "user" | "api_key", id }`.
    pub created_by: Value,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// A pool with its members in rotation order.
#[derive(Clone, PartialEq, Eq)]
pub struct Pool {
    pub record: PoolRecord,
    pub members: Vec<Interviewer>,
}

/// Who writes, for the audit row and `created_by`.
#[derive(Debug, Clone)]
pub struct Writer {
    pub actor: Actor,
    pub trace_id: Option<TraceId>,
    pub now: Timestamp,
}

#[derive(Clone)]
pub struct NewPool {
    pub name: String,
    pub allocation: Allocation,
    pub member_user_ids: Vec<UserId>,
}

#[derive(Clone, Default)]
pub struct PoolChanges {
    pub name: Option<String>,
    pub allocation: Option<Allocation>,
    pub member_user_ids: Option<Vec<UserId>>,
}

#[derive(Debug, thiserror::Error)]
pub enum PoolError {
    #[error("no such pool in the business unit")]
    NotFound,
    #[error("the pool name must have 1 to 80 characters")]
    NameInvalid,
    #[error("another pool of the unit has this name")]
    NameTaken,
    #[error("a pool has 1 to 20 members")]
    MemberCount,
    #[error("a member is named twice")]
    MemberDuplicate,
    /// The positions, in the request's list, of the users who cannot be members.
    #[error("a member cannot interview in the business unit")]
    MemberWithoutAccess(Vec<usize>),
    #[error(transparent)]
    Db(#[from] DbError),
}

fn valid_name(name: &str) -> Result<String, PoolError> {
    let name = name.trim();
    let length = name.chars().count();
    if length == 0 || length > MAX_NAME_CHARS || name.chars().any(char::is_control) {
        return Err(PoolError::NameInvalid);
    }
    Ok(name.to_owned())
}

async fn check_members(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    members: &[UserId],
) -> Result<(), PoolError> {
    if members.is_empty() || members.len() > MAX_MEMBERS {
        return Err(PoolError::MemberCount);
    }
    if members.iter().collect::<BTreeSet<_>>().len() != members.len() {
        return Err(PoolError::MemberDuplicate);
    }
    let able: BTreeSet<UserId> = repo::scheduling::interviewers(tx, unit, members)
        .await?
        .into_iter()
        .filter(|interviewer| interviewer.has_access)
        .map(|interviewer| interviewer.user_id)
        .collect();
    let refused: Vec<usize> = members
        .iter()
        .enumerate()
        .filter(|(_, member)| !able.contains(member))
        .map(|(index, _)| index)
        .collect();
    if refused.is_empty() {
        Ok(())
    } else {
        Err(PoolError::MemberWithoutAccess(refused))
    }
}

async fn audit(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    writer: &Writer,
    event: AuditEvent,
) -> Result<(), DbError> {
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor: writer.actor,
            subject: Subject::BusinessUnit(unit),
            event,
            trace_id: writer.trace_id.clone(),
            occurred_at: writer.now,
        },
    )
    .await
    .map(|_| ())
}

/// The members of each pool, with what decides their eligibility now.
async fn with_members(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    records: Vec<PoolRecord>,
) -> Result<Vec<Pool>, DbError> {
    let ids: Vec<InterviewerPoolId> = records.iter().map(|record| record.id).collect();
    let memberships = repo::scheduling::pool_members(tx, unit, &ids).await?;
    let users: Vec<UserId> = memberships.iter().map(|(_, user)| *user).collect();
    let interviewers: HashMap<UserId, Interviewer> =
        repo::scheduling::interviewers(tx, unit, &users)
            .await?
            .into_iter()
            .map(|interviewer| (interviewer.user_id, interviewer))
            .collect();
    Ok(records
        .into_iter()
        .map(|record| {
            let members = memberships
                .iter()
                .filter(|(pool, _)| *pool == record.id)
                .filter_map(|(_, user)| interviewers.get(user).cloned())
                .collect();
            Pool { record, members }
        })
        .collect())
}

/// The unit's pools, by name.
pub async fn list(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    include_archived: bool,
) -> Result<Vec<Pool>, DbError> {
    let records = repo::scheduling::list_pools(tx, unit, include_archived).await?;
    with_members(tx, unit, records).await
}

pub async fn get(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: InterviewerPoolId,
) -> Result<Pool, PoolError> {
    let record = repo::scheduling::get_pool(tx, unit, id)
        .await?
        .ok_or(PoolError::NotFound)?;
    with_members(tx, unit, vec![record])
        .await?
        .pop()
        .ok_or(PoolError::NotFound)
}

pub async fn create(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    new: NewPool,
    writer: &Writer,
) -> Result<Pool, PoolError> {
    let name = valid_name(&new.name)?;
    check_members(tx, unit, &new.member_user_ids).await?;
    let id = InterviewerPoolId::new();
    let created_by = match writer.actor {
        Actor::ApiKey(key) => json!({ "kind": "api_key", "id": key.as_uuid() }),
        Actor::User(user) | Actor::UserViaMcp { user, .. } => {
            json!({ "kind": "user", "id": user.as_uuid() })
        }
        Actor::Candidate(_) | Actor::System => json!({ "kind": "system" }),
    };
    let record = PoolRecord {
        id,
        name,
        allocation: new.allocation,
        round_robin_cursor: None,
        archived_at: None,
        created_by,
        created_at: writer.now,
        updated_at: writer.now,
    };
    if !repo::scheduling::insert_pool(tx, unit, &record).await? {
        return Err(PoolError::NameTaken);
    }
    repo::scheduling::replace_members(tx, unit, id, &new.member_user_ids).await?;
    let event = AuditEvent::SchedulingPoolCreated {
        pool_id: id,
        member_user_ids: new.member_user_ids,
    };
    audit(tx, unit, writer, event).await?;
    get(tx, unit, id).await
}

/// Changes what is given. A member list replaces the old one; the round robin's cursor stays
/// while its member does.
pub async fn update(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: InterviewerPoolId,
    changes: PoolChanges,
    writer: &Writer,
) -> Result<Pool, PoolError> {
    let mut record = repo::scheduling::lock_pool(tx, unit, id)
        .await?
        .ok_or(PoolError::NotFound)?;
    let before: Vec<UserId> = repo::scheduling::pool_members(tx, unit, &[id])
        .await?
        .into_iter()
        .map(|(_, user)| user)
        .collect();
    let mut fields = Vec::new();
    let (mut added, mut removed) = (Vec::new(), Vec::new());
    if let Some(name) = changes.name {
        let name = valid_name(&name)?;
        if name != record.name {
            record.name = name;
            fields.push("name");
        }
    }
    if let Some(allocation) = changes.allocation
        && allocation != record.allocation
    {
        record.allocation = allocation;
        fields.push("allocation");
    }
    let mut members = None;
    if let Some(after) = changes.member_user_ids {
        check_members(tx, unit, &after).await?;
        if after != before {
            added = after
                .iter()
                .filter(|user| !before.contains(user))
                .copied()
                .collect();
            removed = before
                .iter()
                .filter(|user| !after.contains(user))
                .copied()
                .collect();
            if record
                .round_robin_cursor
                .is_some_and(|cursor| !after.contains(&cursor))
            {
                record.round_robin_cursor = None;
            }
            fields.push("member_user_ids");
            members = Some(after);
        }
    }
    if !fields.is_empty() {
        record.updated_at = writer.now;
        if !repo::scheduling::update_pool(tx, unit, &record).await? {
            return Err(PoolError::NameTaken);
        }
        if let Some(members) = members {
            repo::scheduling::replace_members(tx, unit, id, &members).await?;
        }
        let event = AuditEvent::SchedulingPoolUpdated {
            pool_id: id,
            fields,
            added_user_ids: added,
            removed_user_ids: removed,
        };
        audit(tx, unit, writer, event).await?;
    }
    get(tx, unit, id).await
}

/// Archives the pool. Archiving an archived pool changes nothing.
pub async fn archive(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: InterviewerPoolId,
    writer: &Writer,
) -> Result<Pool, PoolError> {
    let record = repo::scheduling::lock_pool(tx, unit, id)
        .await?
        .ok_or(PoolError::NotFound)?;
    if record.archived_at.is_none() {
        repo::scheduling::archive_pool(tx, unit, id, writer.now).await?;
        audit(
            tx,
            unit,
            writer,
            AuditEvent::SchedulingPoolArchived { pool_id: id },
        )
        .await?;
    }
    get(tx, unit, id).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_missing_thing_is_the_reason() {
        let member = |has_access, status: Option<&str>, has_preferences| {
            Interviewer {
                user_id: UserId::new(),
                display_name: String::new(),
                has_access,
                connection_status: status.map(str::to_owned),
                has_preferences,
            }
            .eligibility()
        };
        use Eligibility::*;
        assert_eq!(member(false, Some("active"), true), NoAccess);
        assert_eq!(member(true, None, true), NotConnected);
        assert_eq!(member(true, Some("needs_reconnect"), false), NeedsReconnect);
        assert_eq!(member(true, Some("active"), false), NoPreferences);
        assert_eq!(member(true, Some("active"), true), Eligible);
    }

    #[test]
    fn interviewers_are_those_who_may_write_feedback() {
        let (organization, unit) = interviewer_roles();
        assert_eq!(organization, ["owner", "admin"]);
        assert_eq!(unit, ["recruiter", "hiring_manager", "interviewer"]);
    }
}
