//! Candidate rights requests and their deadlines (consent and privacy spec §5.6, §7.5).

use jiff::Timestamp;
use uuid::Uuid;

use crate::candidates;
use crate::country_packs::{CountryCode, RightsDeadlines};
use crate::db::DbError;
use crate::fast_apply::ExportCompleteness;
use crate::ids::{AiAuditEntryId, BusinessUnitId, CandidateId, UserId};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, ReceivedVia, Subject, TraceId};
use crate::repo;
use crate::tenancy::TenantTx;

macro_rules! request_values {
    ($name:ident { $($variant:ident => $value:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name { $($variant),+ }

        impl $name {
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $value),+ }
            }

            pub fn parse(value: &str) -> Option<Self> {
                match value {
                    $($value => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

request_values! {
    RequestKind {
        Export => "export",
        Erasure => "erasure",
        HumanReview => "human_review",
        Dispute => "dispute",
    }
}

request_values! {
    RequestStatus {
        AwaitingIdentityCheck => "awaiting_identity_check",
        Open => "open",
        Scheduled => "scheduled",
        Completed => "completed",
        Rejected => "rejected",
    }
}

request_values! {
    Resolution {
        Confirmed => "confirmed",
        Changed => "changed",
        NotApplicable => "not_applicable",
    }
}

request_values! {
    IdentityConfirmedVia {
        StaffCheck => "staff_check",
        EmailLink => "email_link",
    }
}

request_values! {
    RequestedBy {
        Candidate => "candidate",
        Staff => "staff",
        System => "system",
    }
}

impl RequestKind {
    pub fn is_review(self) -> bool {
        matches!(self, Self::HumanReview | Self::Dispute)
    }

    pub fn deadline(self, now: Timestamp, profile: RightsDeadlines) -> Timestamp {
        let days = match self {
            Self::Export => profile.export,
            Self::Erasure => profile.erasure,
            Self::HumanReview | Self::Dispute => profile.review,
        };
        candidates::retention_until(now, days)
    }
}

/// How a request reached the organization and how the person was checked (ADR 0010 section 5).
/// Every field is empty for a request the candidate filed and nobody checked yet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Intake {
    /// For a request staff recorded: how it arrived.
    pub received_via: Option<ReceivedVia>,
    /// The user who stated that they checked the person's identity.
    pub identity_checked_by: Option<UserId>,
    pub identity_confirmed_via: Option<IdentityConfirmedVia>,
    /// The phone revision a statement that named the phone was bound to.
    pub identity_checked_phone_revision: Option<i32>,
}

impl Intake {
    /// Only the statement on this request can authorize a handover for this phone.
    pub(super) fn checked_current_phone(self, current: Option<i32>) -> bool {
        self.identity_confirmed_via == Some(IdentityConfirmedVia::StaffCheck)
            && self.identity_checked_by.is_some()
            && current.is_some()
            && self.identity_checked_phone_revision == current
    }
}

/// A stored request. The message and response may contain personal data.
#[derive(Clone)]
pub struct PrivacyRequest {
    pub id: Uuid,
    pub business_unit_id: BusinessUnitId,
    pub candidate_id: CandidateId,
    pub kind: RequestKind,
    pub status: RequestStatus,
    pub ai_audit_entry_id: Option<AiAuditEntryId>,
    pub message: Option<String>,
    pub resolution: Option<Resolution>,
    pub response: Option<String>,
    pub resolved_by: Option<UserId>,
    pub requested_by: RequestedBy,
    pub due_at: Timestamp,
    pub execute_after: Option<Timestamp>,
    pub created_at: Timestamp,
    pub completed_at: Option<Timestamp>,
    pub intake: Intake,
    /// Set on a completed export: whether it left anything out.
    pub completeness: Option<ExportCompleteness>,
}

impl PrivacyRequest {
    pub fn overdue(&self, now: Timestamp) -> bool {
        matches!(
            self.status,
            RequestStatus::AwaitingIdentityCheck | RequestStatus::Open | RequestStatus::Scheduled
        ) && self.due_at < now
    }

    pub async fn audit(
        &self,
        tx: &mut TenantTx,
        actor: Actor,
        event: AuditEvent,
        trace_id: Option<TraceId>,
        now: Timestamp,
    ) -> Result<(), DbError> {
        repo::audit_logs::append(
            tx,
            &NewAuditEntry {
                business_unit_id: Some(self.business_unit_id),
                actor,
                subject: Subject::Candidate(self.candidate_id),
                event,
                trace_id,
                occurred_at: now,
            },
        )
        .await?;
        Ok(())
    }
}

/// The effective pack combines the controller's rules and the candidate's country of residence.
pub fn deadlines(
    unit_country: &str,
    candidate_country: Option<CountryCode>,
) -> Result<RightsDeadlines, DbError> {
    let unit_country = CountryCode::parse(unit_country)
        .ok_or_else(|| DbError::Query("a business unit holds an unknown country code".into()))?;
    Ok(candidates::effective_profile(unit_country, candidate_country).response_days)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn only_the_checked_revision_can_authorize_a_handover(
            checked in any::<i32>(), other in any::<i32>()
        ) {
            let check = Intake {
                identity_checked_by: Some(UserId::new()),
                identity_confirmed_via: Some(IdentityConfirmedVia::StaffCheck),
                identity_checked_phone_revision: Some(checked),
                ..Intake::default()
            };
            prop_assert!(check.checked_current_phone(Some(checked)));
            prop_assert_eq!(check.checked_current_phone(Some(other)), checked == other);
            prop_assert!(!check.checked_current_phone(None));
            let without_phone = Intake { identity_checked_phone_revision: None, ..check };
            prop_assert!(!without_phone.checked_current_phone(None));
            prop_assert!(!without_phone.checked_current_phone(Some(checked)));
            let without_checker = Intake { identity_checked_by: None, ..check };
            prop_assert!(!without_checker.checked_current_phone(Some(checked)));
            let by_email = Intake {
                identity_confirmed_via: Some(IdentityConfirmedVia::EmailLink),
                ..check
            };
            prop_assert!(!by_email.checked_current_phone(Some(checked)));
        }
    }
}
