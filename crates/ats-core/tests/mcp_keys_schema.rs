//! The storage of MCP keys (MCP spec §5.1; ADR 0020 B1): the `CHECK`s that keep the two kinds of
//! `api_keys` apart, the user's foreign key, and row-level security.

use ats_core::auth::OrgRole;
use ats_core::db;
use ats_core::testing::{self, TestDatabase};

/// The columns that differ between the rows of this test, as SQL literals.
#[derive(Clone, Copy)]
struct Row {
    kind: &'static str,
    scopes: &'static str,
    user_id: &'static str,
    grant_role: &'static str,
    business_unit_id: &'static str,
    expires_at: &'static str,
}

/// A valid MCP key of the user bound to `$2`, at the longest expiry.
const MCP: Row = Row {
    kind: "'mcp'",
    scopes: "'{mcp:invoke}'",
    user_id: "$2",
    grant_role: "NULL",
    business_unit_id: "NULL",
    expires_at: "timestamptz '2026-01-01 00:00:00+00' + interval '90 days'",
};

/// `$1` is the organization and `$2` the creating user. `key_id` must be unique.
fn insert(row: Row, key_id: char) -> String {
    let key_id = String::from(key_id).repeat(16);
    let Row {
        kind,
        scopes,
        user_id,
        grant_role,
        business_unit_id,
        expires_at,
    } = row;
    format!(
        "INSERT INTO api_keys (
             id, organization_id, key_id, secret_hash, name, kind, scopes, user_id,
             grant_role, business_unit_id, created_by, created_at, expires_at
         ) VALUES (
             gen_random_uuid(), $1, '{key_id}', sha256('secret'), 'Agent', {kind}, {scopes},
             {user_id}, {grant_role}, {business_unit_id}, $2,
             timestamptz '2026-01-01 00:00:00+00', {expires_at}
         )"
    )
}

#[tokio::test]
async fn the_two_kinds_of_key_stay_apart_and_inside_their_organization() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, _) = testing::create_organization(&pool, "mcp-schema").await;
    let (other, _) = testing::create_organization(&pool, "mcp-schema-other").await;
    let role = OrgRole::Owner;
    let user = testing::insert_user(&pool, org, "owner@acme.example", role, None).await;
    let colleague = testing::insert_user(&pool, org, "admin@acme.example", role, None).await;
    let stranger = testing::insert_user(&pool, other, "owner@other.example", role, None).await;

    // Two live MCP keys may share a name: only organization key names are unique.
    let mut tx = testing::tenant_tx(&pool, org).await;
    for key_id in ['a', 'b'] {
        let inserted =
            testing::try_execute(&mut tx, &insert(MCP, key_id), org.as_uuid(), user.as_uuid())
                .await;
        assert_eq!(inserted, Ok(1));
    }
    tx.commit().await.unwrap();

    let colleague_literal: &'static str =
        Box::leak(format!("'{}'", colleague.as_uuid()).into_boxed_str());
    let organization = Row {
        kind: "'organization'",
        scopes: "'{}'",
        user_id: "NULL",
        grant_role: "'admin'",
        ..MCP
    };
    let refused = [
        Row {
            scopes: "'{}'",
            ..MCP
        },
        Row {
            scopes: "'{mcp:invoke,admin}'",
            ..MCP
        },
        Row {
            user_id: "NULL",
            ..MCP
        },
        Row {
            user_id: colleague_literal,
            ..MCP
        },
        Row {
            grant_role: "'admin'",
            ..MCP
        },
        Row {
            business_unit_id: "gen_random_uuid()",
            ..MCP
        },
        Row {
            expires_at: "NULL",
            ..MCP
        },
        Row {
            expires_at: "timestamptz '2026-01-01 00:00:00+00' + interval '90 days 1 second'",
            ..MCP
        },
        Row {
            user_id: "$2",
            ..organization
        },
        Row {
            scopes: "'{mcp:invoke}'",
            ..organization
        },
        Row {
            grant_role: "NULL",
            ..organization
        },
    ];
    for (case, row) in refused.into_iter().enumerate() {
        let mut tx = testing::tenant_tx(&pool, org).await;
        let error = testing::try_execute(&mut tx, &insert(row, 'c'), org.as_uuid(), user.as_uuid())
            .await
            .expect_err("the row breaks a constraint");
        assert!(
            error.starts_with("23514") && error.contains("api_keys_kind_shape_check"),
            "case {case}: {error}"
        );
    }

    let mut tx = testing::tenant_tx(&pool, org).await;
    let unknown = Row {
        kind: "'personal'",
        ..MCP
    };
    let error = testing::try_execute(
        &mut tx,
        &insert(unknown, 'c'),
        org.as_uuid(),
        user.as_uuid(),
    )
    .await
    .expect_err("an unknown kind");
    assert!(error.starts_with("23514"), "{error}");

    // A user of another organization.
    let mut tx = testing::tenant_tx(&pool, org).await;
    let error = testing::try_execute(
        &mut tx,
        &insert(MCP, 'c'),
        org.as_uuid(),
        stranger.as_uuid(),
    )
    .await
    .expect_err("a foreign user");
    assert!(error.starts_with("23503"), "{error}");

    // Row-level security: another organization neither reads nor writes these keys.
    let revoke = "UPDATE api_keys SET revoked_at = now() WHERE id <> $1 AND id <> $2";
    let mut tx = testing::tenant_tx(&pool, other).await;
    let changed = testing::try_execute(&mut tx, revoke, org.as_uuid(), user.as_uuid()).await;
    assert_eq!(changed, Ok(0));
    let error = testing::try_execute(&mut tx, &insert(MCP, 'd'), org.as_uuid(), user.as_uuid())
        .await
        .expect_err("a row of another organization");
    assert!(error.starts_with("42501"), "{error}");
    let mut tx = testing::tenant_tx(&pool, org).await;
    let changed = testing::try_execute(&mut tx, revoke, org.as_uuid(), user.as_uuid()).await;
    assert_eq!(changed, Ok(2));
}
