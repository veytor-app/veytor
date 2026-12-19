//! The persisted OIDC flow binds one successful consume to its original organization and provider.
#![cfg(feature = "test-support")]

use ats_core::ai::clock::ManualClock;
use ats_core::auth::OrgRole;
use ats_core::auth::sso::{
    FlowCookie, OidcConfiguration, RedirectPath, SignInFlow, start_configuration,
};
use ats_core::db;
use ats_core::repo::sso;
use ats_core::secret::Secret;
use ats_core::secrets::SecretKeys;
use ats_core::testing::{self, TestDatabase};
use sha2::{Digest, Sha256};

#[tokio::test]
async fn a_flow_stores_only_the_lookup_hash_and_is_consumed_once_for_its_tenant() {
    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();

    let (a, _) = testing::create_organization(&pool, "sso-tenant-a").await;
    let (b, _) = testing::create_organization(&pool, "sso-tenant-b").await;
    let owner_a = testing::insert_user(&pool, a, "owner@example.com", OrgRole::Owner, None).await;
    let owner_b = testing::insert_user(&pool, b, "owner@example.com", OrgRole::Owner, None).await;
    let keys = SecretKeys::parse(&Secret::new(
        "1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into(),
    ))
    .unwrap();
    let mut configuration = OidcConfiguration {
        issuer: "https://identity-a.example.com/".into(),
        client_id: "client".into(),
        client_secret: Some(Secret::new("provider client secret".into())),
        allowed_email_domains: vec!["example.com".into()],
        enabled: true,
    };
    let now = "2026-11-30T10:00:00Z".parse().unwrap();
    let clock = ManualClock::new(now);

    for (org, owner, issuer) in [
        (a, owner_a, "https://identity-a.example.com/"),
        (b, owner_b, "https://identity-b.example.com/"),
    ] {
        let mut tx = testing::tenant_tx(&pool, org).await;
        configuration.issuer = issuer.into();
        sso::save(&mut tx, &configuration, owner, now, Some(&keys))
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    let cookie = FlowCookie::generate();
    let redirect = RedirectPath::parse(Some("/home")).unwrap();
    let start = start_configuration(&pool, "sso-tenant-a")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(start.organization_id(), a);
    assert!(start.begin(&pool, &cookie, &redirect, now).await.unwrap());
    let snapshots = testing::snapshot(&pool, "sso_sign_in_flows").await;
    assert_eq!(snapshots.len(), 1);
    let row = &snapshots[0];
    for secret in [
        cookie.expose(),
        &cookie.state(),
        &cookie.nonce(),
        &cookie.pkce_verifier(),
    ] {
        assert!(!row.contains(secret));
    }
    let row: serde_json::Value = serde_json::from_str(row).unwrap();
    let expected = Sha256::digest(format!("veytor-sso-flow\0{}", cookie.expose()));
    assert_eq!(row["lookup_key"], format!("\\x{}", hex::encode(expected)));

    let wrong_state = SignInFlow::consume(&pool, &cookie, &FlowCookie::generate().state(), &clock)
        .await
        .unwrap();
    assert!(matches!(wrong_state, SignInFlow::Invalid(None)));
    let state = cookie.state();
    let (first, second) = tokio::join!(
        SignInFlow::consume(&pool, &cookie, &state, &clock),
        SignInFlow::consume(&pool, &cookie, &state, &clock),
    );
    let (SignInFlow::Consumed(flow), SignInFlow::Invalid(Some(reused_org))) =
        (match (first.unwrap(), second.unwrap()) {
            (invalid @ SignInFlow::Invalid(_), consumed) => (consumed, invalid),
            other => other,
        })
    else {
        panic!("exactly one callback should consume the flow");
    };

    assert_eq!(reused_org, a);
    assert_eq!(flow.organization_id(), a);
    assert_eq!(flow.redirect(), "/home");
    assert_eq!(
        flow.configuration(&pool).await.unwrap().unwrap().issuer,
        "https://identity-a.example.com/"
    );

    let mut tx_a = testing::tenant_tx(&pool, a).await;
    configuration.issuer = "https://replaced-identity.example.com/".into();
    sso::save(&mut tx_a, &configuration, owner_a, now, Some(&keys))
        .await
        .unwrap();
    tx_a.commit().await.unwrap();
    assert!(flow.configuration(&pool).await.unwrap().is_none());
    pool.close().await;
}
