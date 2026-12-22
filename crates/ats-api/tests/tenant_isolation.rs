//! Zero cross-tenant access with the repositories' explicit `organization_id` filters and
//! row-level security both in place:
//!
//! - ATS-001 S1 AC 11: sign-in, sessions, and the S1 repository functions;
//! - ATS-001 S4 AC 5: every operation of the OpenAPI document, called with another
//!   organization's IDs, in four shards of the generated cases that run in parallel.

mod common;
mod isolation;

use isolation::operations::{SHARD_SEEDS, check_fresh_shard, check_shard};

#[test]
fn no_session_ever_reads_or_changes_another_organizations_rows() {
    assert!(!ats_core::testing::explicit_tenant_filter_removed());
    isolation::check(24);
}

// One test per shard below.
const _: () = assert!(SHARD_SEEDS.len() == 4);

#[test]
fn no_operation_reaches_another_organization_1_of_4() {
    assert!(!ats_core::testing::explicit_tenant_filter_removed());
    check_shard(0);
}

#[test]
fn no_operation_reaches_another_organization_2_of_4() {
    assert!(!ats_core::testing::explicit_tenant_filter_removed());
    check_shard(1);
}

#[test]
fn no_operation_reaches_another_organization_3_of_4() {
    assert!(!ats_core::testing::explicit_tenant_filter_removed());
    check_shard(2);
}

#[test]
fn no_operation_reaches_another_organization_4_of_4() {
    assert!(!ats_core::testing::explicit_tenant_filter_removed());
    check_shard(3);
}

/// The fresh-seed shard: cases from a seed taken afresh per run (or from
/// `VEYTOR_ISOLATION_SEED`), printed on failure so the run reproduces with that seed.
#[test]
fn no_operation_reaches_another_organization_fresh_seed() {
    assert!(!ats_core::testing::explicit_tenant_filter_removed());
    check_fresh_shard();
}
