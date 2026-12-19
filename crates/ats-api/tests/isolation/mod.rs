//! The tenant isolation property (ATS-001 S1 AC 11, spec §12): generated organizations with
//! random users and sessions, where no session of one organization ever reads or changes a row
//! of another through any S1 operation. Shared by two test binaries: one with the repositories'
//! explicit `organization_id` filters, and one without them, where row-level security alone
//! must hold.
#![allow(dead_code)]

pub mod operations;
mod sso;
pub mod switches;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use ats_core::auth::password::{Argon2Passwords, PasswordHasher};
use ats_core::auth::sign_in::{SignInAttempt, SignInService};
use ats_core::auth::{OrgRole, SessionSettings};
use ats_core::ids::{BusinessUnitId, OrganizationId, UserId};
use ats_core::repo;
use ats_core::secret::Secret;
use ats_core::tenancy::TenantTx;
use ats_core::testing;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use sqlx::PgPool;

use crate::common::{self, AuthApp, ORIGIN};

/// The shared pool of addresses: the same email often appears in several organizations.
const EMAILS: [&str; 5] = [
    "ana@example.com",
    "bo@example.com",
    "cy@example.com",
    "di@example.com",
    "ed@example.com",
];
const PASSWORDS: [&str; 2] = ["first long password", "second long password"];

#[derive(Debug, Clone)]
struct UserSpec {
    email: usize,
    role: OrgRole,
    password: usize,
}

#[derive(Debug, Clone)]
struct TenantSpec {
    users: Vec<UserSpec>,
    extra_units: usize,
}

#[derive(Debug, Clone)]
pub struct Scenario {
    tenants: Vec<TenantSpec>,
    /// (tenant, user) pairs whose session signs out.
    sign_outs: Vec<(usize, usize)>,
}

fn role() -> impl Strategy<Value = OrgRole> {
    prop_oneof![
        Just(OrgRole::Owner),
        Just(OrgRole::Admin),
        Just(OrgRole::Member)
    ]
}

fn tenant() -> impl Strategy<Value = TenantSpec> {
    (
        proptest::collection::btree_set(0..EMAILS.len(), 1..=3),
        proptest::collection::vec((role(), 0..PASSWORDS.len()), 3),
        0usize..=2,
    )
        .prop_map(|(emails, specs, extra_units)| TenantSpec {
            users: emails
                .into_iter()
                .zip(specs)
                .map(|(email, (role, password))| UserSpec {
                    email,
                    role,
                    password,
                })
                .collect(),
            extra_units,
        })
}

pub fn scenario() -> impl Strategy<Value = Scenario> {
    (
        proptest::collection::vec(tenant(), 2..=3),
        proptest::collection::vec((0usize..3, 0usize..3), 0..4),
    )
        .prop_map(|(tenants, sign_outs)| Scenario { tenants, sign_outs })
}

struct User {
    id: UserId,
    email: &'static str,
    password: usize,
    role: OrgRole,
}

struct Tenant {
    id: OrganizationId,
    slug: String,
    units: BTreeSet<BusinessUnitId>,
    users: Vec<User>,
}

/// Every row of the tenant tables that belongs to `organization`, as JSON text.
async fn rows_of(pool: &PgPool, organization: OrganizationId) -> Vec<String> {
    let id = organization.to_string();
    let mut rows = Vec::new();
    for table in ["organizations", "business_units", "users", "sessions"] {
        for row in testing::snapshot(pool, table).await {
            let value: serde_json::Value = serde_json::from_str(&row).unwrap();
            let owner = value
                .get("organization_id")
                .or_else(|| value.get("id").filter(|_| table == "organizations"))
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            if owner == id {
                rows.push(format!("{table}: {row}"));
            }
        }
    }
    rows
}

/// A distinct client address per sign-in, so the per-IP limit never interferes.
fn next_peer() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::SeqCst);
    format!("10.{}.{}.{}", (n >> 16) & 255, (n >> 8) & 255, n & 255)
}

fn next_slug() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!("tenant-{}", NEXT.fetch_add(1, Ordering::SeqCst))
}

async fn create(app: &AuthApp, spec: &TenantSpec, hashes: &[String]) -> Tenant {
    let slug = next_slug();
    let (id, first_unit) = testing::create_organization(&app.pool, &slug).await;
    let mut units = BTreeSet::from([first_unit]);
    for n in 0..spec.extra_units {
        units.insert(testing::create_business_unit(&app.pool, id, &format!("unit {n}")).await);
    }
    let mut users = Vec::new();
    for user in &spec.users {
        let email = EMAILS[user.email];
        let user_id = testing::insert_user(
            &app.pool,
            id,
            email,
            user.role,
            Some(&hashes[user.password]),
        )
        .await;
        users.push(User {
            id: user_id,
            email,
            password: user.password,
            role: user.role,
        });
    }
    Tenant {
        id,
        slug,
        units,
        users,
    }
}

/// Checks a `Me` body against the caller's own tenant and user.
fn assert_own_me(me: &serde_json::Value, tenant: &Tenant, user: &User) {
    assert_eq!(me["organization"]["id"], tenant.id.to_string(), "{me}");
    assert_eq!(me["organization"]["slug"], tenant.slug.as_str());
    assert_eq!(me["user"]["id"], user.id.to_string());
    let listed: BTreeSet<String> = me["business_units"]
        .as_array()
        .unwrap()
        .iter()
        .map(|unit| unit["id"].as_str().unwrap().to_owned())
        .collect();
    let granted: BTreeSet<String> = me["permissions"]["business_units"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    let own: BTreeSet<String> = tenant.units.iter().map(ToString::to_string).collect();
    match user.role {
        OrgRole::Owner | OrgRole::Admin => {
            assert_eq!(listed, own, "{me}");
            assert_eq!(granted, own, "{me}");
        }
        OrgRole::Member => {
            assert!(listed.is_empty() && granted.is_empty(), "{me}");
        }
    }
}

/// One generated case.
async fn run_case(app: &AuthApp, hashes: &[String], scenario: Scenario) {
    let mut tenants = Vec::new();
    for spec in &scenario.tenants {
        tenants.push(create(app, spec, hashes).await);
    }

    // Every user signs in to their own organization and sees only its rows.
    let mut tokens: BTreeMap<(usize, usize), String> = BTreeMap::new();
    for (t, tenant) in tenants.iter().enumerate() {
        for (u, user) in tenant.users.iter().enumerate() {
            let response = common::sign_in_from(
                &app.router,
                &next_peer(),
                &tenant.slug,
                user.email,
                PASSWORDS[user.password],
            )
            .await;
            assert_eq!(response.status, 200, "{}", response.text);
            assert_own_me(&response.json(), tenant, user);
            let token = response.session_cookie();
            let me = common::me(&app.router, &token).await;
            assert_eq!(me.status, 200, "{}", me.text);
            assert_own_me(&me.json(), tenant, user);
            tokens.insert((t, u), token);
        }
    }

    // Credentials of one organization's user never open another organization, unless that
    // organization has its own user with the same email and password; then it is that user.
    for (a, target) in tenants.iter().enumerate() {
        for (b, source) in tenants.iter().enumerate() {
            if a == b {
                continue;
            }
            for user in &source.users {
                let response = common::sign_in_from(
                    &app.router,
                    &next_peer(),
                    &target.slug,
                    user.email,
                    PASSWORDS[user.password],
                )
                .await;
                match target
                    .users
                    .iter()
                    .find(|own| own.email == user.email && own.password == user.password)
                {
                    Some(own) => {
                        assert_eq!(response.status, 200, "{}", response.text);
                        assert_own_me(&response.json(), target, own);
                    }
                    None => assert_eq!(response.status, 401, "{}", response.text),
                }
            }
        }
    }

    // Repository functions in one organization's tenant transaction never read or change
    // another organization's rows, even when handed their IDs.
    let service = SignInService::new(
        app.pool.clone(),
        app.passwords.clone(),
        SessionSettings::default(),
    );
    for (t, tenant) in tenants.iter().enumerate() {
        let user = &tenant.users[0];
        let signed_in = service
            .sign_in(
                SignInAttempt {
                    organization_slug: tenant.slug.clone(),
                    email: user.email.to_owned(),
                    password: Secret::new(PASSWORDS[user.password].to_owned()),
                    client_ip: next_peer().parse().unwrap(),
                },
                common::start_time(),
            )
            .await
            .expect("sign in");
        let mut tx = TenantTx::begin(&app.pool, signed_in.principal.scope())
            .await
            .unwrap();
        let organization = repo::organizations::current(&mut tx)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(organization.id, tenant.id);
        let units: BTreeSet<_> = repo::business_units::list(
            &mut tx,
            &ats_core::auth::permissions::BusinessUnitFilter::All,
            true,
        )
        .await
        .unwrap()
        .into_iter()
        .map(|unit| unit.id)
        .collect();
        assert_eq!(units, tenant.units);
        for (o, other) in tenants.iter().enumerate() {
            if o == t {
                continue;
            }
            for foreign in &other.users {
                assert!(
                    repo::users::get(&mut tx, foreign.id)
                        .await
                        .unwrap()
                        .is_none()
                );
                assert!(
                    !repo::users::record_sign_in(
                        &mut tx,
                        foreign.id,
                        common::start_time(),
                        Some("x")
                    )
                    .await
                    .unwrap()
                );
            }
        }
        tx.commit().await.unwrap();
    }

    // Signing out a session of one organization changes no row of another.
    for &(t, u) in &scenario.sign_outs {
        let Some(token) = tokens.get(&(t % tenants.len(), u)).cloned() else {
            continue;
        };
        let t = t % tenants.len();
        let others: Vec<_> = (0..tenants.len()).filter(|o| *o != t).collect();
        let mut before = Vec::new();
        for &o in &others {
            before.push(rows_of(&app.pool, tenants[o].id).await);
        }
        let response = common::sign_out(&app.router, Some(&token), Some(ORIGIN)).await;
        assert_eq!(response.status, 204, "{}", response.text);
        assert_eq!(common::me(&app.router, &token).await.status, 401);
        for (i, &o) in others.iter().enumerate() {
            assert_eq!(rows_of(&app.pool, tenants[o].id).await, before[i]);
        }
    }
    // Every session that did not sign out still works and still sees only its own rows.
    for ((t, u), token) in &tokens {
        let response = common::me(&app.router, token).await;
        let signed_out = scenario
            .sign_outs
            .iter()
            .any(|&(st, su)| st % tenants.len() == *t && su == *u);
        if signed_out {
            assert_eq!(response.status, 401);
        } else {
            assert_eq!(response.status, 200, "{}", response.text);
            assert_own_me(&response.json(), &tenants[*t], &tenants[*t].users[*u]);
        }
    }
}

/// Runs the property: `cases` generated scenarios on one database, as a role that cannot
/// bypass row-level security.
pub fn check(cases: u32) {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let app = runtime.block_on(AuthApp::new());
    runtime.block_on(common::assert_rls_applies(&app.pool));
    let hashes: Vec<String> = PASSWORDS
        .iter()
        .map(|password| Argon2Passwords::new().hash(password).unwrap())
        .collect();
    let mut runner = TestRunner::new(Config {
        cases,
        failure_persistence: None,
        ..Config::default()
    });
    let app = Arc::new(app);
    let result = runner.run(&scenario(), |scenario| {
        runtime.block_on(run_case(&app, &hashes, scenario));
        Ok(())
    });
    if let Err(err) = result {
        panic!("{err}");
    }
}
