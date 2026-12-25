//! ATS-001 S4 AC 3: `AuthContext::require` and `require_in`, extracted from a real session of a
//! user with each organization role and each business unit role, checked against every row of
//! the role matrix as the spec's table reads (`ats_core::testing::spec_matrix`).

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;

use ats_api::app::AppState;
use ats_api::auth::AuthContext;
use ats_core::ai::ManualClock;
use ats_core::auth::OrgRole;
use ats_core::auth::permissions::{
    AuthError, BusinessUnitFilter, BusinessUnitRole, OrgPermission, UnitPermission,
};
use ats_core::ids::BusinessUnitId;
use ats_core::testing::{self, spec_matrix};
use axum::body::Body;
use axum::extract::FromRequestParts;
use axum::http::Request;

async fn context(state: &AppState, token: &str) -> AuthContext {
    let request = Request::get("/v1/me")
        .header("cookie", format!("__Host-talvoro_session={token}"))
        .body(Body::empty())
        .unwrap();
    let (mut parts, _) = request.into_parts();
    AuthContext::from_request_parts(&mut parts, state)
        .await
        .expect("the session authenticates")
}

fn expect(held: bool) -> Result<(), AuthError> {
    if held {
        Ok(())
    } else {
        Err(AuthError::Forbidden)
    }
}

#[tokio::test]
async fn require_and_require_in_follow_every_row_of_the_matrix() {
    let app = common::AuthApp::new().await;
    common::assert_rls_applies(&app.pool).await;
    // The matrix covers `client_reviewer`, which is inert without `white_label_rpo`.
    let state = AppState::new(app.pool.clone(), ats_core::testing::digest_keys())
        .with_clock(Arc::new(ManualClock::new(common::start_time())))
        .with_extensions(common::white_label_extensions());
    let (organization, unit) = testing::create_organization(&app.pool, "acme").await;
    let other = testing::create_business_unit(&app.pool, organization, "other").await;
    testing::set_business_unit_state(&app.pool, unit, false, true).await;

    // Owners, admins, and a member without a membership.
    for role in OrgRole::ALL {
        let user = testing::insert_user(
            &app.pool,
            organization,
            &format!("{}@example.com", role.as_str()),
            role,
            None,
        )
        .await;
        let token = common::session_for(&app.pool, organization, user).await;
        let ctx = context(&state, &token).await;
        assert_eq!(ctx.organization_id, organization);
        assert!(ctx.memberships.is_empty());
        for permission in OrgPermission::ALL {
            assert_eq!(
                ctx.require(permission),
                expect(spec_matrix::user_holds(role, &[], permission)),
                "{role:?} {permission:?}"
            );
        }
        for permission in UnitPermission::ALL {
            for business_unit in [unit, other] {
                assert_eq!(
                    ctx.require_in(business_unit, permission),
                    expect(spec_matrix::user_holds_in(role, None, permission)),
                    "{role:?} {permission:?}"
                );
            }
        }
        let expected_filter = match role {
            OrgRole::Owner | OrgRole::Admin => BusinessUnitFilter::All,
            OrgRole::Member => BusinessUnitFilter::Only(BTreeSet::new()),
        };
        assert_eq!(ctx.visible_business_units(), expected_filter, "{role:?}");
    }

    // A member with each business unit role in one unit.
    for role in BusinessUnitRole::ALL {
        let user = testing::insert_user(
            &app.pool,
            organization,
            &format!("{}@example.com", role.as_str()),
            OrgRole::Member,
            None,
        )
        .await;
        testing::insert_membership(&app.pool, organization, user, unit, role).await;
        let token = common::session_for(&app.pool, organization, user).await;
        let ctx = context(&state, &token).await;
        assert_eq!(ctx.memberships.get(&unit), Some(&role));
        for permission in OrgPermission::ALL {
            assert_eq!(
                ctx.require(permission),
                expect(spec_matrix::user_holds(
                    OrgRole::Member,
                    &[role],
                    permission
                )),
                "{role:?} {permission:?}"
            );
        }
        for permission in UnitPermission::ALL {
            assert_eq!(
                ctx.require_in(unit, permission),
                expect(spec_matrix::user_holds_in(
                    OrgRole::Member,
                    Some(role),
                    permission
                )),
                "{role:?} {permission:?} in its unit"
            );
            assert_eq!(
                ctx.require_in(other, permission),
                Err(AuthError::Forbidden),
                "{role:?} {permission:?} in another unit"
            );
        }
        assert_eq!(
            ctx.visible_business_units(),
            BusinessUnitFilter::Only(BTreeSet::from([unit]))
        );
    }
}

/// Memberships are loaded on every request, with no cache: a change takes effect at once.
#[tokio::test]
async fn memberships_are_read_on_every_request() {
    let app = common::AuthApp::new().await;
    let state = AppState::new(app.pool.clone(), ats_core::testing::digest_keys())
        .with_clock(Arc::new(ManualClock::new(common::start_time())));
    let (organization, unit) = testing::create_organization(&app.pool, "acme").await;
    let user = testing::insert_user(
        &app.pool,
        organization,
        "m@example.com",
        OrgRole::Member,
        None,
    )
    .await;
    let token = common::session_for(&app.pool, organization, user).await;
    assert!(context(&state, &token).await.memberships.is_empty());
    testing::insert_membership(
        &app.pool,
        organization,
        user,
        unit,
        BusinessUnitRole::Recruiter,
    )
    .await;
    let ctx = context(&state, &token).await;
    assert_eq!(ctx.require_in(unit, UnitPermission::JobsManage), Ok(()));
    // A unit ID the organization does not have is never granted.
    let foreign: BusinessUnitId = testing::create_organization(&app.pool, "other").await.1;
    assert_eq!(
        ctx.require_in(foreign, UnitPermission::BusinessUnitRead),
        Err(AuthError::Forbidden)
    );
}
