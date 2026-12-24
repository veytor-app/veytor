//! ATS-001 S1 AC 11 and S4 AC 5: the same properties with every repository's explicit
//! `organization_id` filter removed (a test-only build switch), so row-level security alone
//! separates tenants. The S4 property runs in eight shards of its generated cases, in parallel.
//!
//! In a binary of its own: removing the filter affects the whole process, and every test here
//! that touches the database removes it first.

mod common;
mod isolation;

use isolation::operations::{SHARD_SEEDS, check_fresh_shard, check_shard};

fn remove_explicit_tenant_filter() {
    ats_core::testing::remove_explicit_tenant_filter();
    assert!(ats_core::testing::explicit_tenant_filter_removed());
}

#[test]
fn row_level_security_alone_keeps_tenants_apart() {
    remove_explicit_tenant_filter();
    isolation::check(24);
}

// One test per shard below.
const _: () = assert!(SHARD_SEEDS.len() == 8);

#[test]
fn no_operation_reaches_another_organization_1_of_8() {
    remove_explicit_tenant_filter();
    check_shard(0);
}

#[test]
fn no_operation_reaches_another_organization_2_of_8() {
    remove_explicit_tenant_filter();
    check_shard(1);
}

#[test]
fn no_operation_reaches_another_organization_3_of_8() {
    remove_explicit_tenant_filter();
    check_shard(2);
}

#[test]
fn no_operation_reaches_another_organization_4_of_8() {
    remove_explicit_tenant_filter();
    check_shard(3);
}

#[test]
fn no_operation_reaches_another_organization_5_of_8() {
    remove_explicit_tenant_filter();
    check_shard(4);
}

#[test]
fn no_operation_reaches_another_organization_6_of_8() {
    remove_explicit_tenant_filter();
    check_shard(5);
}

#[test]
fn no_operation_reaches_another_organization_7_of_8() {
    remove_explicit_tenant_filter();
    check_shard(6);
}

#[test]
fn no_operation_reaches_another_organization_8_of_8() {
    remove_explicit_tenant_filter();
    check_shard(7);
}

/// The fresh-seed shard: cases from a seed taken afresh per run (or from
/// `VEYTOR_ISOLATION_SEED`), printed on failure so the run reproduces with that seed.
#[test]
fn no_operation_reaches_another_organization_fresh_seed() {
    remove_explicit_tenant_filter();
    check_fresh_shard();
}
