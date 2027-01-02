//! Repository functions for tenant-owned tables (REL-01).
//!
//! Every function takes `&mut TenantTx` and runs only in it. Every query also filters explicitly
//! by the transaction's organization, written `/*tenant*/organization_id = $1` (or
//! `/*tenant*/id = $1` on `organizations`), with `$1` always bound to
//! [`crate::tenancy::TenantTx::organization_id`]: never an ID from a request. Row-level security is the second
//! layer behind that filter. The `test-support` build can remove every marked filter, so the
//! tenant isolation property test proves that row-level security holds alone.

use std::borrow::Cow;

use jiff::Timestamp;

pub mod ai_audit;
pub mod api_keys;
pub mod applications;
pub mod audit_logs;
pub mod authorization;
pub mod booking;
pub mod business_units;
pub mod calendar_connections;
pub(crate) mod candidate_data;
pub mod candidates;
pub mod career_site_brief;
pub mod career_site_public;
pub mod career_site_revisions;
pub mod export_requests;
pub mod identity_quota;
pub mod imports;
pub mod invitations;
pub mod job_discovery;
pub(crate) mod job_gate;
pub mod job_public;
/// Read access to job approvals. Status writes live in the workflow.
pub mod job_workflow {
    pub use crate::jobs::workflow::{JobApproval, UNIT_QUERIES, list, pending_of, principal_names};
}
pub mod jobs;
pub mod llm_credentials;
pub mod mcp_keys;
pub mod memberships;
pub mod messaging_accounts;
pub(crate) mod messaging_sessions;
pub mod number_locks;
pub mod object_deletions;
pub mod organizations;
pub mod outreach;
pub mod password_resets;
pub(crate) mod phone_state;
pub mod pipeline;
pub mod portal;
pub mod privacy_consents;
pub mod privacy_notice;
pub mod privacy_requests;
pub mod reports;
pub mod scheduling;
pub mod screening_answer_scores;
pub(crate) mod screening_audio;
pub mod screening_question_sets;
pub mod sessions;
pub mod spam_clusters;
pub mod sso;
pub mod stage_automation_runs;
pub mod users;
pub mod webhooks;

/// Marks the explicit tenant filter in a query.
const TENANT_FILTER: &str = "/*tenant*/";

/// The query text to run: `query` itself, or, in a test-support build with the filter removed,
/// `query` with every marked tenant filter replaced by a condition that is always true.
pub(crate) fn tenant_sql(query: &'static str) -> Cow<'static, str> {
    record_query(query);
    debug_assert!(
        query.contains(TENANT_FILTER),
        "a tenant query lacks its filter"
    );
    #[cfg(feature = "test-support")]
    if crate::testing::explicit_tenant_filter_removed() {
        return Cow::Owned(without_tenant_filter(query));
    }
    Cow::Borrowed(query)
}

/// Notes that a repository query ran, so a test can prove it exercised every query of a module
/// (`crate::testing::recorded_queries`). Does nothing outside the `test-support` build.
pub(crate) fn record_query(query: &'static str) {
    #[cfg(feature = "test-support")]
    crate::testing::record_query(query);
    #[cfg(not(feature = "test-support"))]
    let _ = query;
}

/// Replaces every `/*tenant*/<column> = $1` with `$1::uuid IS NOT NULL`, which keeps `$1` bound.
#[cfg(any(test, feature = "test-support"))]
fn without_tenant_filter(query: &str) -> String {
    let mut out = String::with_capacity(query.len());
    let mut rest = query;
    while let Some(start) = rest.find(TENANT_FILTER) {
        out.push_str(&rest[..start]);
        let after = &rest[start + TENANT_FILTER.len()..];
        let end = after
            .find(" = $1")
            .expect("a tenant filter compares a column with $1")
            + " = $1".len();
        out.push_str("$1::uuid IS NOT NULL");
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

/// A timestamp as whole microseconds since the Unix epoch, the form every query binds
/// (`to_timestamp($n::float8 / 1000000)`) and reads (`epoch_micros(column)`).
pub(crate) fn micros(at: Timestamp) -> i64 {
    at.as_microsecond()
}

pub(crate) fn from_micros(micros: i64) -> Timestamp {
    Timestamp::from_microsecond(micros).unwrap_or(Timestamp::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removing_the_filter_keeps_every_other_condition() {
        assert_eq!(
            without_tenant_filter(
                "SELECT a FROM t WHERE /*tenant*/organization_id = $1 AND id = $2"
            ),
            "SELECT a FROM t WHERE $1::uuid IS NOT NULL AND id = $2"
        );
        assert_eq!(
            without_tenant_filter("SELECT 1 FROM organizations WHERE /*tenant*/id = $1"),
            "SELECT 1 FROM organizations WHERE $1::uuid IS NOT NULL"
        );
    }

    #[test]
    fn micros_round_trip() {
        let at: Timestamp = "2026-11-30T10:15:30.123456Z".parse().unwrap();
        assert_eq!(from_micros(micros(at)), at);
    }
}
