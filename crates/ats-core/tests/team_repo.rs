//! ATS-001 S6, REL-01: every repository query the team API added filters explicitly on the
//! transaction's organization, and the member directory also on the business unit. Proven
//! through the repository API on a real PostgreSQL 17 database: each function runs in a tenant
//! transaction where row-level security lets every row through, so only the queries' own
//! filters keep another organization's rows (and another unit's members) out.

use std::collections::BTreeMap;

use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::auth::{OrgRole, UserStatus};
use ats_core::db;
use ats_core::ids::{InvitationId, OrganizationId, UserId};
use ats_core::repo;
use ats_core::repo::invitations::NewInvitation;
use ats_core::repo::users::UnitAccess;
use ats_core::testing::{self, TestDatabase};
use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;

fn now() -> Timestamp {
    "2026-12-01T10:00:00Z".parse().unwrap()
}

async fn migrated(test_db: &TestDatabase) -> PgPool {
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    pool
}

/// Every row of every tenant table that belongs to `organization`, read in system scope.
async fn rows_of(pool: &PgPool, organization: OrganizationId) -> Vec<String> {
    let id = organization.to_string();
    let mut rows = Vec::new();
    for table in testing::tenant_tables(pool).await {
        for row in testing::snapshot(pool, &table).await {
            if row.contains(&id) {
                rows.push(format!("{table}: {row}"));
            }
        }
    }
    rows
}

/// Which of `organizations` another transaction cannot lock `FOR UPDATE` without waiting.
async fn organizations_locked<const N: usize>(
    pool: &PgPool,
    organizations: [OrganizationId; N],
) -> Vec<OrganizationId> {
    let mut locked = Vec::new();
    for organization in organizations {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        let result = sqlx::query("SELECT id FROM organizations WHERE id = $1 FOR UPDATE NOWAIT")
            .bind(organization.as_uuid())
            .fetch_one(&mut *tx)
            .await;
        match result {
            Ok(_) => {}
            Err(sqlx::Error::Database(err)) if err.code().as_deref() == Some("55P03") => {
                locked.push(organization);
            }
            Err(err) => panic!("lock the organization: {err}"),
        }
        tx.rollback().await.unwrap();
    }
    locked
}

#[tokio::test]
async fn the_team_queries_filter_on_the_organization_and_the_unit() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let (a, a1) = testing::create_organization(&pool, "org-a").await;
    let a2 = testing::create_business_unit(&pool, a, "Second").await;
    let (b, b1) = testing::create_organization(&pool, "org-b").await;
    let user =
        |org, email: &'static str, role| testing::insert_user(&pool, org, email, role, Some("x"));
    let a_owner = user(a, "owner@example.com", OrgRole::Owner).await;
    let a_recruiter = user(a, "rec@example.com", OrgRole::Member).await;
    let a_elsewhere = user(a, "else@example.com", OrgRole::Member).await;
    let b_owner = user(b, "owner@example.com", OrgRole::Owner).await;
    let b_member = user(b, "member@example.com", OrgRole::Member).await;
    testing::insert_membership(&pool, a, a_recruiter, a1, BusinessUnitRole::Recruiter).await;
    testing::insert_membership(&pool, a, a_elsewhere, a2, BusinessUnitRole::Interviewer).await;
    testing::insert_membership(&pool, b, b_member, b1, BusinessUnitRole::Recruiter).await;
    for (org, owner) in [(a, a_owner), (b, b_owner)] {
        testing::insert_session(&pool, org, owner, now()).await;
    }
    let (b_invitation, b_token) = testing::insert_invitation(
        &pool,
        b,
        b_owner,
        "new@example.com",
        OrgRole::Member,
        &[(b1, BusinessUnitRole::Recruiter)],
        now(),
    )
    .await;
    testing::insert_password_reset(&pool, b, b_owner, now()).await;
    let b_rows = rows_of(&pool, b).await;

    let mut tx = testing::tenant_tx_without_row_level_security(&pool, a).await;

    // users
    let listed: Vec<UserId> = repo::users::list(&mut tx, None)
        .await
        .unwrap()
        .into_iter()
        .map(|u| u.id)
        .collect();
    assert_eq!(listed.len(), 3);
    assert!(!listed.contains(&b_owner) && !listed.contains(&b_member));
    assert_eq!(
        repo::users::list(&mut tx, Some(UserStatus::Deactivated))
            .await
            .unwrap()
            .len(),
        0
    );
    assert!(
        !repo::users::email_taken(&mut tx, "member@example.com")
            .await
            .unwrap()
    );
    assert!(
        repo::users::email_taken(&mut tx, "rec@example.com")
            .await
            .unwrap()
    );
    assert_eq!(repo::users::count_active_owners(&mut tx).await.unwrap(), 1);
    assert!(repo::users::get(&mut tx, b_owner).await.unwrap().is_none());
    assert!(
        repo::users::update(&mut tx, b_member, "Taken", OrgRole::Admin)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        !repo::users::set_status(&mut tx, b_member, UserStatus::Deactivated)
            .await
            .unwrap()
    );
    assert!(
        repo::users::password_hash(&mut tx, b_owner)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        repo::users::lock_for_sign_in(&mut tx, b_owner)
            .await
            .unwrap()
            .is_none()
    );
    // organizations: the key share lock takes this organization's row, and only it.
    assert!(repo::organizations::key_share(&mut tx).await.unwrap());
    assert_eq!(organizations_locked(&pool, [a, b]).await, [a]);
    assert!(
        !repo::users::set_password_hash(&mut tx, b_owner, "y")
            .await
            .unwrap()
    );

    // The member directory: this unit's members and the organization's owners only.
    let members: BTreeMap<UserId, UnitAccess> = repo::users::members_of_unit(&mut tx, a1)
        .await
        .unwrap()
        .into_iter()
        .map(|(user, access)| (user.id, access))
        .collect();
    assert_eq!(
        members,
        BTreeMap::from([
            (a_owner, UnitAccess::Organization),
            (
                a_recruiter,
                UnitAccess::Membership(BusinessUnitRole::Recruiter)
            ),
        ])
    );
    // Another organization's unit lists nobody: neither its members nor ours.
    assert!(
        repo::users::members_of_unit(&mut tx, b1)
            .await
            .unwrap()
            .is_empty()
    );

    // memberships
    let all = repo::memberships::all(&mut tx).await.unwrap();
    assert_eq!(all.len(), 2);
    assert!(!all.contains_key(&b_member));
    assert_eq!(
        repo::memberships::delete_for_user(&mut tx, b_member)
            .await
            .unwrap(),
        0
    );

    // sessions
    assert_eq!(
        repo::sessions::revoke_for_user(&mut tx, b_owner, None, now())
            .await
            .unwrap(),
        0
    );

    // invitations: a new invitation to an address with a pending invitation in another
    // organization leaves that one alone.
    assert!(
        repo::invitations::get(&mut tx, b_invitation)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        repo::invitations::list_pending(&mut tx)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        repo::invitations::resend(&mut tx, b_invitation, [7; 32], now(), now())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        !repo::invitations::revoke(&mut tx, b_invitation, now())
            .await
            .unwrap()
    );
    assert!(
        !repo::invitations::mark_accepted(&mut tx, b_invitation, b_token.hash(), now())
            .await
            .unwrap()
    );
    // The observed-version statements and the newest-row read of S8a3 stay inside the
    // organization too.
    assert!(
        repo::invitations::newest_for_address(&mut tx, "new@example.com")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        repo::invitations::resend_observed(
            &mut tx,
            b_invitation,
            b_token.hash(),
            [7; 32],
            now(),
            now()
        )
        .await
        .unwrap()
        .is_none()
    );
    assert!(
        !repo::invitations::revoke_observed(&mut tx, b_invitation, b_token.hash(), now())
            .await
            .unwrap()
    );
    assert!(
        repo::business_units::get_many(&mut tx, &[b1])
            .await
            .unwrap()
            .is_empty()
    );
    let memberships = BTreeMap::from([(a1, BusinessUnitRole::Interviewer)]);
    let created = repo::invitations::create(
        &mut tx,
        &NewInvitation {
            id: InvitationId::new(),
            email: "new@example.com",
            org_role: OrgRole::Member,
            memberships: &memberships,
            invited_by: a_owner,
            token_hash: [9; 32],
            now: now(),
            expires_at: "2026-12-08T10:00:00Z".parse().unwrap(),
        },
    )
    .await
    .unwrap();
    assert_eq!(created.memberships, memberships);
    assert_eq!(
        repo::invitations::list_pending(&mut tx)
            .await
            .unwrap()
            .into_iter()
            .map(|i| i.id)
            .collect::<Vec<_>>(),
        vec![created.id]
    );

    // password reset tokens: consuming another organization's token by its ID does nothing.
    let reset_rows = testing::snapshot(&pool, "password_reset_tokens").await;
    let b_reset: serde_json::Value = serde_json::from_str(&reset_rows[0]).unwrap();
    let b_token_id: uuid::Uuid = b_reset["id"].as_str().unwrap().parse().unwrap();
    let b_hash_hex = b_reset["token_hash"]
        .as_str()
        .unwrap()
        .trim_start_matches("\\x");
    let b_hash: Vec<u8> = (0..64)
        .step_by(2)
        .map(|i| u8::from_str_radix(&b_hash_hex[i..i + 2], 16).unwrap())
        .collect();
    assert!(
        !repo::password_resets::consume(&mut tx, b_token_id, b_hash.try_into().unwrap(), now())
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();

    assert_eq!(
        rows_of(&pool, b).await,
        b_rows,
        "another organization's rows changed"
    );
    let ran = testing::recorded_queries();
    for query in repo::users::UNIT_QUERIES {
        assert!(ran.contains(query), "not exercised by this test:\n{query}");
    }
}

/// ADR 0007 §2 step 3, spec §7.5 (s): a resend `UPDATE` or a replacement revoke that carries an
/// observed token hash which is no longer the stored one changes no row, so it is a conflict and
/// never a success; the newest row of an address is found whatever its status.
#[tokio::test]
async fn an_observed_version_that_changed_matches_no_row() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let (org, unit) = testing::create_organization(&pool, "observed").await;
    let owner =
        testing::insert_user(&pool, org, "owner@example.com", OrgRole::Owner, Some("x")).await;
    let (id, token) = testing::insert_invitation(
        &pool,
        org,
        owner,
        "invitee@example.com",
        OrgRole::Member,
        &[(unit, BusinessUnitRole::Recruiter)],
        now(),
    )
    .await;
    let later: Timestamp = "2026-12-01T10:00:01Z".parse().unwrap();
    let expires = ats_core::auth::invitations::expiry(later);
    let mut tx = testing::tenant_tx(&pool, org).await;
    let newest = repo::invitations::newest_for_address(&mut tx, "invitee@example.com")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(newest.id, id);
    assert!(newest.is_pending());
    assert_eq!(newest.token_hash, token.hash());

    // Another writer's resend committed: the observed hash no longer matches.
    let resent =
        repo::invitations::resend_observed(&mut tx, id, token.hash(), [1; 32], later, expires)
            .await
            .unwrap();
    assert!(resent.is_some());
    assert!(
        repo::invitations::resend_observed(&mut tx, id, token.hash(), [2; 32], later, expires)
            .await
            .unwrap()
            .is_none(),
        "a resend of a stale version changes no row"
    );
    assert!(
        !repo::invitations::revoke_observed(&mut tx, id, token.hash(), later)
            .await
            .unwrap(),
        "a revoke of a stale version changes no row"
    );
    assert!(
        repo::invitations::revoke_observed(&mut tx, id, [1; 32], later)
            .await
            .unwrap()
    );
    // Revoked: still the newest row of the address, no longer pending, and never resent.
    let newest = repo::invitations::newest_for_address(&mut tx, "invitee@example.com")
        .await
        .unwrap()
        .unwrap();
    assert!(!newest.is_pending());
    assert!(
        repo::invitations::resend_observed(&mut tx, id, [1; 32], [3; 32], later, expires)
            .await
            .unwrap()
            .is_none()
    );
    tx.commit().await.unwrap();
}

/// The last sign-in time keeps the later of two sign-ins, but not a time more than 5 minutes
/// ahead of the one being recorded: a server whose clock ran ahead stored it.
#[tokio::test]
async fn a_last_sign_in_time_in_the_future_is_corrected() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let (org, _) = testing::create_organization(&pool, "clock").await;
    let (other, _) = testing::create_organization(&pool, "other").await;
    let user =
        testing::insert_user(&pool, org, "user@example.com", OrgRole::Owner, Some("x")).await;
    let outsider =
        testing::insert_user(&pool, other, "user@example.com", OrgRole::Owner, Some("x")).await;
    let ahead = now() + SignedDuration::from_hours(1);
    let mut tx = testing::tenant_tx(&pool, other).await;
    assert!(
        repo::users::record_sign_in(&mut tx, outsider, ahead, None)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();

    let skew = SignedDuration::from_mins(5);
    let microsecond = SignedDuration::from_micros(1);
    let mut tx = testing::tenant_tx(&pool, org).await;
    for (at, stored) in [
        (ahead, ahead),
        (now(), now()),
        (now() - skew, now()),
        (now() - skew - microsecond, now() - skew - microsecond),
        (now(), now()),
    ] {
        assert!(
            repo::users::record_sign_in(&mut tx, user, at, None)
                .await
                .unwrap()
        );
        let found = repo::users::get(&mut tx, user).await.unwrap().unwrap();
        assert_eq!(found.last_sign_in_at, Some(stored), "sign-in at {at}");
    }
    assert!(
        !repo::users::record_sign_in(&mut tx, outsider, now(), None)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();

    let mut tx = testing::tenant_tx(&pool, other).await;
    let found = repo::users::get(&mut tx, outsider).await.unwrap().unwrap();
    assert_eq!(found.last_sign_in_at, Some(ahead));
}
