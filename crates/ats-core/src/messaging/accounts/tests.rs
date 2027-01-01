use super::*;
use crate::secrets::test_key_entry;

fn whatsapp() -> NewAccountInput {
    NewAccountInput {
        kind: ChannelKind::Whatsapp,
        display_name: "  Main number ".to_owned(),
        sender_id: "109876543210".to_owned(),
        provider_account_id: "2233445566".to_owned(),
        access_secret: Secret::new(" EAAG-token ".to_owned()),
        webhook_secret: Some(Secret::new("app-secret".to_owned())),
        templates: None,
    }
}

fn sms() -> NewAccountInput {
    NewAccountInput {
        kind: ChannelKind::Sms,
        display_name: "US SMS".to_owned(),
        sender_id: "+15551230000".to_owned(),
        provider_account_id: format!("AC{}", "a1".repeat(16)),
        access_secret: Secret::new("auth-token".to_owned()),
        webhook_secret: None,
        templates: None,
    }
}

fn pointers(issues: &[FieldIssue]) -> Vec<&'static str> {
    issues.iter().map(|i| i.pointer).collect()
}

fn templates() -> Templates {
    let set = |name: &str| TemplateSet {
        name: name.to_owned(),
        languages: TemplateLanguages {
            en_us: "en_US".to_owned(),
            pt_br: "pt_BR".to_owned(),
        },
    };
    Templates {
        opening: Some(set("screening_opening")),
        resume: Some(set("screening_resume")),
        ..Templates::default()
    }
}

#[test]
fn a_valid_whatsapp_account_is_trimmed() {
    let valid = validate_new(whatsapp()).unwrap();
    assert_eq!(valid.display_name, "Main number");
    assert_eq!(valid.access_secret.expose(), "EAAG-token");
    assert!(valid.templates.is_empty());
}

#[test]
fn a_valid_sms_account_has_no_webhook_secret_and_no_templates() {
    let valid = validate_new(sms()).unwrap();
    assert!(valid.webhook_secret.is_none());
    let mut input = sms();
    input.webhook_secret = Some(Secret::new("x".to_owned()));
    input.templates = Some(templates());
    let issues = validate_new(input).unwrap_err();
    assert_eq!(pointers(&issues), ["/webhook_secret", "/templates"]);
}

#[test]
fn a_whatsapp_account_needs_its_app_secret() {
    let mut input = whatsapp();
    input.webhook_secret = None;
    let issues = validate_new(input).unwrap_err();
    assert_eq!(issues[0].code, "webhook_secret.required");
}

#[test]
fn identifiers_follow_each_providers_shape() {
    for (sender, ok) in [
        ("+15551230000", true),
        ("+4915112345678", true),
        ("15551230000", false),
        ("+05551230000", false),
        ("+1555", false),
        ("+1555123000011111", false),
        ("+1555 123 0000", false),
    ] {
        let mut input = sms();
        input.sender_id = sender.to_owned();
        assert_eq!(validate_new(input).is_ok(), ok, "{sender}");
    }
    for (sid, ok) in [
        (format!("AC{}", "0F".repeat(16)), true),
        (format!("SK{}", "0f".repeat(16)), false),
        ("AC123".to_owned(), false),
        (format!("AC{}", "g1".repeat(16)), false),
    ] {
        let mut input = sms();
        input.provider_account_id = sid.clone();
        assert_eq!(validate_new(input).is_ok(), ok, "{sid}");
    }
    let mut input = whatsapp();
    input.sender_id = "12ab".to_owned();
    input.provider_account_id = String::new();
    assert_eq!(
        pointers(&validate_new(input).unwrap_err()),
        ["/sender_id", "/provider_account_id"]
    );
}

#[test]
fn the_email_channel_has_no_account() {
    let mut input = whatsapp();
    input.kind = ChannelKind::Email;
    let issues = validate_new(input).unwrap_err();
    assert_eq!(issues[0].code, "kind.unsupported");
}

#[test]
fn names_and_secrets_have_limits_and_no_control_characters() {
    for name in [
        "",
        "   ",
        &"n".repeat(81),
        "bad\u{0}name",
        "evil\u{202E}name",
    ] {
        let mut input = whatsapp();
        input.display_name = name.to_owned();
        assert!(validate_new(input).is_err(), "{name:?}");
    }
    let mut input = whatsapp();
    input.display_name = "n".repeat(80);
    assert!(validate_new(input).is_ok());
    for value in ["", "  ", &"s".repeat(4097), "to\nken"] {
        let mut input = whatsapp();
        input.access_secret = Secret::new(value.to_owned());
        assert_eq!(
            pointers(&validate_new(input).unwrap_err()),
            ["/access_secret"],
            "{value:?}"
        );
    }
}

#[test]
fn no_issue_echoes_a_submitted_value() {
    let mut input = whatsapp();
    input.display_name = String::new();
    input.sender_id = "CANARY-sender".to_owned();
    input.access_secret = Secret::new(String::new());
    input.webhook_secret = Some(Secret::new("\u{0}CANARY-secret".to_owned()));
    let text = format!("{:?}", validate_new(input).unwrap_err());
    assert!(!text.contains("CANARY"), "{text}");
}

#[test]
fn templates_name_a_provider_template_and_its_language_codes() {
    let mut input = whatsapp();
    input.templates = Some(templates());
    assert!(validate_new(input).is_ok());
    let mut bad = templates();
    bad.opening.as_mut().unwrap().name = "Not Valid".to_owned();
    bad.opening.as_mut().unwrap().languages.pt_br = "pt-BR".to_owned();
    bad.resume.as_mut().unwrap().languages.en_us = String::new();
    let mut input = whatsapp();
    input.templates = Some(bad);
    assert_eq!(
        pointers(&validate_new(input).unwrap_err()),
        [
            "/templates/opening/name",
            "/templates/opening/languages/pt-BR",
            "/templates/resume/languages/en-US"
        ]
    );
}

#[test]
fn templates_reject_unknown_members_and_default_absent_ones() {
    let parsed: Templates = serde_json::from_str("{}").unwrap();
    assert!(parsed.is_empty());
    assert_eq!(serde_json::to_string(&parsed).unwrap(), "{}");
    assert!(serde_json::from_str::<Templates>(r#"{"closing":{}}"#).is_err());
    let with_extra = r#"{"opening":{"name":"a","languages":{"en-US":"en","pt-BR":"pt"},"x":1}}"#;
    assert!(serde_json::from_str::<Templates>(with_extra).is_err());
    let round: Templates =
        serde_json::from_str(&serde_json::to_string(&templates()).unwrap()).unwrap();
    assert_eq!(round, templates());
}

#[test]
fn a_patch_checks_only_what_it_submits_against_the_accounts_kind() {
    let patch = validate_patch(ChannelKind::Sms, AccountPatchInput::default()).unwrap();
    assert!(patch.display_name.is_none() && patch.access_secret.is_none());
    let issues = validate_patch(
        ChannelKind::Sms,
        AccountPatchInput {
            webhook_secret: Some(Secret::new("x".to_owned())),
            sender_id: Some("15551230000".to_owned()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_eq!(pointers(&issues), ["/sender_id", "/webhook_secret"]);
}

#[test]
fn a_change_names_the_fields_it_changes_and_which_need_the_provider() {
    let stored = Templates::default();
    let current = CurrentAccount {
        display_name: "Main number",
        sender_id: "109876543210",
        provider_account_id: "2233445566",
        templates: &stored,
    };
    let same = ValidPatch {
        display_name: Some("Main number".to_owned()),
        sender_id: Some("109876543210".to_owned()),
        templates: Some(Templates::default()),
        ..Default::default()
    };
    assert!(changed_fields(&same, &current).is_empty());
    let renamed = ValidPatch {
        display_name: Some("Renamed".to_owned()),
        ..Default::default()
    };
    let changed = changed_fields(&renamed, &current);
    assert_eq!(changed, BTreeSet::from([AccountField::DisplayName]));
    assert!(!needs_provider_check(&changed));
    assert!(!changed.iter().any(|f| f.is_verification_material()));
    let rotated = ValidPatch {
        webhook_secret: Some(Secret::new("new".to_owned())),
        templates: Some(templates()),
        ..Default::default()
    };
    let changed = changed_fields(&rotated, &current);
    assert_eq!(
        changed,
        BTreeSet::from([AccountField::WebhookSecret, AccountField::Templates])
    );
    assert!(needs_provider_check(&changed));
    let token = ValidPatch {
        access_secret: Some(Secret::new("new".to_owned())),
        ..Default::default()
    };
    assert!(needs_provider_check(&changed_fields(&token, &current)));
}

fn keys() -> SecretKeys {
    SecretKeys::parse(&Secret::new(test_key_entry(1, 0x42))).unwrap()
}

#[test]
fn secrets_are_encrypted_and_bound_to_their_organization_and_column() {
    let keys = keys();
    let (org, other) = (OrganizationId::new(), OrganizationId::new());
    let value = Secret::new("CANARY-provider-token".to_owned());
    let stored = encrypt_secret(Some(&keys), org, ACCESS_COLUMN, &value).unwrap();
    assert!(!String::from_utf8_lossy(&stored).contains("CANARY"));
    let back = decrypt_secret(Some(&keys), org, ACCESS_COLUMN, &stored).unwrap();
    assert_eq!(back.expose(), value.expose());
    assert!(matches!(
        decrypt_secret(Some(&keys), other, ACCESS_COLUMN, &stored),
        Err(SecretError::Decrypt(DecryptError::Rejected))
    ));
    assert!(matches!(
        decrypt_secret(Some(&keys), org, WEBHOOK_COLUMN, &stored),
        Err(SecretError::Decrypt(DecryptError::Rejected))
    ));
}

#[test]
fn without_keys_nothing_is_encrypted_or_read() {
    let value = Secret::new("x".to_owned());
    assert!(matches!(
        encrypt_secret(None, OrganizationId::new(), ACCESS_COLUMN, &value),
        Err(SecretError::NotConfigured)
    ));
    assert!(matches!(
        decrypt_secret(None, OrganizationId::new(), ACCESS_COLUMN, b"x"),
        Err(SecretError::NotConfigured)
    ));
}

#[test]
fn verify_tokens_are_random_url_safe_and_32_bytes_long() {
    let (a, b) = (
        generate_verify_token().unwrap(),
        generate_verify_token().unwrap(),
    );
    assert_ne!(a.expose(), b.expose());
    assert_eq!(a.expose().len(), 43);
    assert!(
        a.expose()
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    );
}

#[test]
fn the_webhook_secret_digest_is_stable_and_hides_the_secret() {
    let secret = Secret::new("CANARY-app-secret".to_owned());
    let key = crate::testing::screening_hash_key();
    let digest = key.webhook_secret_digest(&secret);
    assert_eq!(digest, key.webhook_secret_digest(&secret));
    assert_eq!(
        hex::encode(digest),
        "bece13872d0c23b4f9e673819e11d7f902b7a1e98a9fb6eef27bfd3cf31cb424"
    );
    assert_ne!(
        digest,
        key.webhook_secret_digest(&Secret::new("other".to_owned()))
    );
}

mod properties {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        /// Whatever staff submit, a valid account is trimmed and within its limits, and an
        /// invalid one names its fields without echoing a value.
        #[test]
        fn validation_never_echoes_and_always_trims(
            name in ".{0,120}",
            sender in ".{0,40}",
            provider in ".{0,40}",
            token in ".{0,60}",
        ) {
            let input = NewAccountInput {
                kind: ChannelKind::Whatsapp,
                display_name: name.clone(),
                sender_id: sender.clone(),
                provider_account_id: provider.clone(),
                access_secret: Secret::new(token.clone()),
                webhook_secret: Some(Secret::new("app-secret".to_owned())),
                templates: None,
            };
            match validate_new(input) {
                Ok(valid) => {
                    prop_assert_eq!(valid.display_name.as_str(), valid.display_name.trim());
                    prop_assert!((1..=MAX_DISPLAY_NAME_CHARS).contains(&valid.display_name.chars().count()));
                    prop_assert!(!has_control_characters(&valid.display_name));
                    prop_assert!(valid.sender_id.bytes().all(|b| b.is_ascii_digit()));
                    prop_assert!(valid.provider_account_id.bytes().all(|b| b.is_ascii_digit()));
                    prop_assert_eq!(valid.access_secret.expose().as_str(), valid.access_secret.expose().trim());
                }
                Err(issues) => {
                    prop_assert!(!issues.is_empty());
                    let text = format!("{issues:?}");
                    for submitted in [&name, &sender, &provider, &token] {
                        if submitted.chars().count() >= 6 {
                            prop_assert!(!text.contains(submitted.as_str()));
                        }
                    }
                }
            }
        }

        /// A secret that was encrypted for one organization and column decrypts only there.
        #[test]
        fn a_ciphertext_decrypts_only_in_its_own_context(value in ".{1,200}") {
            let keys = keys();
            let (org, other) = (OrganizationId::new(), OrganizationId::new());
            let stored = encrypt_secret(Some(&keys), org, ACCESS_COLUMN, &Secret::new(value.clone())).unwrap();
            let back = decrypt_secret(Some(&keys), org, ACCESS_COLUMN, &stored).unwrap();
            prop_assert_eq!(back.expose(), &value);
            prop_assert!(decrypt_secret(Some(&keys), other, ACCESS_COLUMN, &stored).is_err());
            prop_assert!(decrypt_secret(Some(&keys), org, WEBHOOK_COLUMN, &stored).is_err());
        }
    }
}
