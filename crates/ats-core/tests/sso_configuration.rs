//! Provider-independent validation and secret binding for the organization OIDC configuration.

use ats_core::auth::sso::{ConfigurationError, OidcConfiguration, client_secret_context};
use ats_core::ids::OrganizationId;
use ats_core::secret::Secret;
use ats_core::secrets::SecretKeys;
use proptest::prelude::*;

const ISSUER: &str = "https://identity.example.com/oidc/";
const CLIENT_ID: &str = "client";
const DOMAIN: &str = "example.com";

fn configuration() -> OidcConfiguration {
    OidcConfiguration {
        issuer: ISSUER.into(),
        client_id: CLIENT_ID.into(),
        client_secret: Some(Secret::new("provider key".into())),
        allowed_email_domains: vec![DOMAIN.into()],
        enabled: true,
    }
}

#[test]
fn issuer_is_exact_after_trimming_and_domains_are_canonical() {
    let input = OidcConfiguration {
        issuer: format!("  {ISSUER}  "),
        allowed_email_domains: vec![" EXAMPLE.COM. ".into(), DOMAIN.into(), "other.com".into()],
        ..configuration()
    };
    let valid = input.validate(None, false).unwrap();
    assert_eq!(valid.issuer, ISSUER);
    assert_eq!(valid.allowed_email_domains, [DOMAIN, "other.com"]);
    assert_eq!(valid.client_id, CLIENT_ID);
    assert!(valid.enabled);
}

#[test]
fn issuer_rejects_insecure_syntax_and_http_is_local_with_explicit_permission() {
    for issuer in [
        "http://identity.example.com",
        "https://identity.example.com?",
        "https://identity.example.com#",
        "https://user@identity.example.com",
        "https://@identity.example.com",
        "/oidc/",
    ] {
        let input = OidcConfiguration {
            issuer: issuer.into(),
            ..configuration()
        };
        assert_eq!(
            input.validate(None, true).unwrap_err(),
            ConfigurationError::IssuerInvalidUrl,
            "{issuer}"
        );
    }

    for issuer in [
        "http://127.0.0.1:8000",
        "http://[::1]:8000",
        "http://localhost:8000",
    ] {
        let input = OidcConfiguration {
            issuer: issuer.into(),
            ..configuration()
        };
        assert_eq!(
            input.clone().validate(None, false).unwrap_err(),
            ConfigurationError::IssuerInvalidUrl
        );
        assert_eq!(input.validate(None, true).unwrap().issuer, issuer);
    }
}

#[test]
fn configuration_validates_in_order_and_a_secret_cannot_follow_a_changed_identity() {
    let input = OidcConfiguration {
        client_secret: None,
        ..configuration()
    };
    assert_eq!(
        input.clone().validate(None, false).unwrap_err(),
        ConfigurationError::ClientSecretRequired
    );
    assert_eq!(
        input
            .clone()
            .validate(Some((ISSUER.trim_end_matches('/'), CLIENT_ID)), false)
            .unwrap_err(),
        ConfigurationError::ClientSecretRequired
    );
    assert_eq!(
        input
            .clone()
            .validate(Some((ISSUER, "different")), false)
            .unwrap_err(),
        ConfigurationError::ClientSecretRequired
    );
    assert!(
        input
            .validate(Some((ISSUER, CLIENT_ID)), false)
            .unwrap()
            .client_secret
            .is_none()
    );

    let input = OidcConfiguration {
        client_id: "\r".into(),
        client_secret: None,
        ..configuration()
    };
    assert_eq!(
        input.validate(None, false).unwrap_err(),
        ConfigurationError::ClientIdInvalid
    );
    let input = OidcConfiguration {
        client_secret: Some(Secret::new("".into())),
        ..configuration()
    };
    assert_eq!(
        input.validate(None, false).unwrap_err(),
        ConfigurationError::ClientSecretInvalid
    );
}

#[test]
fn domain_errors_name_the_input_position_and_bound_the_normalized_set() {
    for domain in [
        "*.example.com",
        "com",
        "a..org",
        "a-.org",
        "éxample.org",
        "example.com..",
    ] {
        let input = OidcConfiguration {
            allowed_email_domains: vec![DOMAIN.into(), domain.into()],
            ..configuration()
        };
        assert_eq!(
            input.validate(None, false).unwrap_err(),
            ConfigurationError::DomainInvalid(1)
        );
    }

    let input = OidcConfiguration {
        allowed_email_domains: vec![],
        ..configuration()
    };
    assert_eq!(
        input.validate(None, false).unwrap_err(),
        ConfigurationError::DomainsRequired
    );
    let input = OidcConfiguration {
        allowed_email_domains: (0..21).map(|i| format!("org-{i}.example.com")).collect(),
        ..configuration()
    };
    assert_eq!(
        input.validate(None, false).unwrap_err(),
        ConfigurationError::DomainsTooMany
    );
}

#[test]
fn ciphertext_is_bound_to_the_organization_table_and_column() {
    let keys = SecretKeys::parse(&Secret::new(
        "1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_owned(),
    ))
    .unwrap();
    let first = OrganizationId::from_uuid(uuid::Uuid::new_v4());
    let second = OrganizationId::from_uuid(uuid::Uuid::new_v4());
    let plaintext = b"example provider client secret";
    let ciphertext = keys
        .encrypt(plaintext, &client_secret_context(first))
        .unwrap();
    assert_eq!(
        keys.decrypt(&ciphertext, &client_secret_context(first))
            .unwrap()
            .expose()
            .as_slice(),
        plaintext
    );
    assert!(
        keys.decrypt(&ciphertext, &client_secret_context(second))
            .is_err()
    );
    let mut wrong_column = client_secret_context(first);
    wrong_column.column = "issuer";
    assert!(keys.decrypt(&ciphertext, &wrong_column).is_err());
    let mut wrong_table = client_secret_context(first);
    wrong_table.table = "sso_sign_in_flows";
    assert!(keys.decrypt(&ciphertext, &wrong_table).is_err());
}

proptest! {
    #[test]
    fn repeated_mixed_case_domains_count_as_one(label in "[a-z]{1,15}", repetitions in 21usize..50) {
        let domain = format!("{label}.example");
        let input = OidcConfiguration {
            allowed_email_domains: vec![format!(" {}. ", domain.to_ascii_uppercase()); repetitions],
            ..configuration()
        };
        let normalized = input.validate(None, false).unwrap();
        prop_assert_eq!(normalized.allowed_email_domains, vec![domain]);
    }
}
