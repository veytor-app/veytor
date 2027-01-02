//! ATS-001 S10 AC 5, spec §9.3, and enterprise license spec §10 (D2): the Enterprise binary
//! reproduces the edition parity transcript of the Community binary `ats-api`. Without a valid
//! `white_label_rpo` license for the scenario's organization it does so with nothing normalized
//! but the license status; with one, with the edition and the modules normalized and the AI
//! interview invitation, which the license opens, left out (ADR 0026 A6).
#![cfg(feature = "enterprise")]

use ats_core::testing::TestDatabase;
use ats_ee::license::issue::sign;

const PRIVATE: &[u8] = include_bytes!("fixtures/test-license-private-key.pk8");

/// A key signed with the test key pair, every module on.
fn key(organization: &str, expires_at: &str) -> String {
    let payload = serde_json::json!({
        "license_id": "0199c0de-0000-7000-8000-00000000a002",
        "licensee": "Acme GmbH",
        "org_id": organization,
        "tier": "enterprise",
        "max_seats": 1000,
        "enabled_modules": [
            "sso_saml", "white_label_rpo", "outcome_ledger",
            "enterprise_country_packs", "advanced_compliance_exports",
        ],
        "issued_at": "2020-01-01T00:00:00Z",
        "expires_at": expires_at,
    });
    sign(payload.to_string().as_bytes(), PRIVATE).expect("a signed key")
}

/// The real Enterprise binary that trusts the test key only.
const BINARY: &str = env!("CARGO_BIN_EXE_veytor-ee-test");

async fn falls_back(license_key: Option<String>, public_as_community: bool) {
    let test_db = TestDatabase::create().await;
    ats_diff_oracle::assert_fallback_parity(
        BINARY,
        &test_db.url(),
        license_key,
        public_as_community,
    )
    .await;
}

#[tokio::test]
async fn the_enterprise_binary_reproduces_the_edition_parity_transcript() {
    let test_db = TestDatabase::create().await;
    ats_diff_oracle::assert_edition_parity(env!("CARGO_BIN_EXE_veytor-ee"), &test_db.url(), None)
        .await;
}

#[tokio::test]
async fn without_a_key_the_enterprise_build_is_the_community_edition() {
    falls_back(None, false).await;
}

#[tokio::test]
async fn with_only_a_tampered_key_it_is_the_community_edition() {
    let mut tampered = key(ats_diff_oracle::ORGANIZATION_ID, "2099-01-01T00:00:00Z");
    tampered.insert(tampered.len() / 2, 'A');
    falls_back(Some(tampered), false).await;
}

#[tokio::test]
async fn with_an_expired_license_it_is_the_community_edition() {
    let expired = key(ats_diff_oracle::ORGANIZATION_ID, "2021-01-01T00:00:00Z");
    falls_back(Some(expired), false).await;
}

#[tokio::test]
async fn with_another_organizations_license_it_is_the_community_edition() {
    let other = key(
        "0199c0de-0000-7000-8000-000000000002",
        "2099-01-01T00:00:00Z",
    );
    falls_back(Some(other), true).await;
}

#[tokio::test]
async fn with_a_valid_license_it_reproduces_the_transcript() {
    let test_db = TestDatabase::create().await;
    let valid = key(ats_diff_oracle::ORGANIZATION_ID, "2099-01-01T00:00:00Z");
    ats_diff_oracle::assert_licensed_parity(BINARY, &test_db.url(), valid).await;
}
