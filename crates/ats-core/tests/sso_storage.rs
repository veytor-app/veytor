//! OIDC configuration storage uses tenant-scoped transactions and encrypted client secrets.
#![cfg(feature = "test-support")]

use ats_core::auth::OrgRole;
use ats_core::auth::sso::OidcConfiguration;
use ats_core::db;
use ats_core::repo::sso::{self, SaveError};
use ats_core::secret::Secret;
use ats_core::secrets::SecretKeys;
use ats_core::testing::{self, TestDatabase};

#[tokio::test]
async fn storage_requires_encryption_and_keeps_the_secret_only_for_the_same_identity() {
    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, _) = testing::create_organization(&pool, "sso-org").await;
    let owner = testing::insert_user(&pool, org, "owner@example.com", OrgRole::Owner, None).await;
    let keys = SecretKeys::parse(&Secret::new(
        "1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into(),
    ))
    .unwrap();
    let mut configuration = OidcConfiguration {
        issuer: "https://identity.example.com/".into(),
        client_id: "client".into(),
        client_secret: Some(Secret::new("provider client secret".into())),
        allowed_email_domains: vec!["example.com".into()],
        enabled: true,
    };
    let now = "2026-11-30T10:00:00Z".parse().unwrap();

    let mut tx = testing::tenant_tx(&pool, org).await;
    assert!(matches!(
        sso::save(&mut tx, &configuration, owner, now, None).await,
        Err(SaveError::EncryptionNotConfigured)
    ));
    assert!(sso::get(&mut tx).await.unwrap().is_none());
    let saved = sso::save(&mut tx, &configuration, owner, now, Some(&keys))
        .await
        .unwrap();
    assert_eq!(saved.updated_by, owner);
    assert_eq!(saved.updated_at, now);
    assert_eq!(
        saved.client_secret(&keys, org).unwrap().expose().as_slice(),
        b"provider client secret"
    );
    assert!(!format!("{saved:?}").contains("provider client secret"));

    configuration.client_secret = None;
    configuration.enabled = false;
    let edited = sso::save(&mut tx, &configuration, owner, now, None)
        .await
        .unwrap();
    assert!(!edited.enabled);
    assert_eq!(
        edited.client_secret(&keys, org),
        saved.client_secret(&keys, org)
    );

    configuration.client_id = "another client".into();
    assert!(matches!(
        sso::save(&mut tx, &configuration, owner, now, Some(&keys)).await,
        Err(SaveError::SecretRequired)
    ));
    assert_eq!(sso::get(&mut tx).await.unwrap().unwrap(), edited);
    assert!(sso::delete(&mut tx).await.unwrap());
    assert!(!sso::delete(&mut tx).await.unwrap());
    tx.commit().await.unwrap();

    let executed = testing::recorded_queries();
    assert!(sso::QUERIES.iter().all(|query| executed.contains(query)));
    pool.close().await;
}

#[tokio::test]
async fn configuration_operations_cannot_see_or_change_another_tenants_row() {
    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org_a, _) = testing::create_organization(&pool, "sso-org-a").await;
    let (org_b, _) = testing::create_organization(&pool, "sso-org-b").await;
    let owner_a =
        testing::insert_user(&pool, org_a, "owner@example.com", OrgRole::Owner, None).await;
    let owner_b =
        testing::insert_user(&pool, org_b, "owner@example.com", OrgRole::Owner, None).await;
    let keys = SecretKeys::parse(&Secret::new(
        "1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into(),
    ))
    .unwrap();
    let mut configuration = OidcConfiguration {
        issuer: "https://identity.example.com/".into(),
        client_id: "same client".into(),
        client_secret: Some(Secret::new("provider client secret".into())),
        allowed_email_domains: vec!["example.com".into()],
        enabled: true,
    };
    let now = "2026-11-30T10:00:00Z".parse().unwrap();

    let mut tx_a = testing::tenant_tx(&pool, org_a).await;
    let saved_a = sso::save(&mut tx_a, &configuration, owner_a, now, Some(&keys))
        .await
        .unwrap();
    tx_a.commit().await.unwrap();

    let mut tx_b = testing::tenant_tx(&pool, org_b).await;
    configuration.client_secret = None;
    assert!(sso::get(&mut tx_b).await.unwrap().is_none());
    assert!(matches!(
        sso::save(&mut tx_b, &configuration, owner_b, now, Some(&keys)).await,
        Err(SaveError::SecretRequired)
    ));
    assert!(!sso::delete(&mut tx_b).await.unwrap());
    tx_b.commit().await.unwrap();

    let mut tx_a = testing::tenant_tx(&pool, org_a).await;
    assert_eq!(sso::get(&mut tx_a).await.unwrap().unwrap(), saved_a);
    tx_a.commit().await.unwrap();
    pool.close().await;
}
