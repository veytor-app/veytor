use ats_core::{db, testing::TestDatabase};

#[tokio::test]
async fn outreach_stops_survive_contact_changes_and_deduplicate_only_keyword_replays() {
    use ats_core::{ids::UserId, testing};

    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "outreach-stops").await;
    let candidate = testing::insert_candidate(
        &pool,
        org,
        unit,
        UserId::new(),
        "Ada Example",
        "ada@example.org",
        jiff::Timestamp::now(),
    )
    .await;
    let mut tx = testing::tenant_tx(&pool, org).await;
    let key = testing::screening_hash_key();
    let phone = "+14155550123";
    let hash = key.address_digest(org, ats_core::messaging::ChannelKind::Sms, phone);
    let email = key.address_digest(
        org,
        ats_core::messaging::ChannelKind::Email,
        "ada@example.org",
    );
    let phone_hex = hex::encode(hash);
    let email_hex = hex::encode(email);
    ats_core::repo::candidates::get_for_update(&mut tx, unit, candidate)
        .await
        .unwrap()
        .unwrap();
    ats_core::repo::outreach::lock_addresses(&mut tx, &key, Some("ada@example.org"), Some(phone))
        .await
        .unwrap();
    testing::execute_plain(
        &mut tx,
        &format!(
            "INSERT INTO outreach_candidate_opt_outs (organization_id, business_unit_id, candidate_id, source)
             VALUES ('{org}', '{unit}', '{candidate}', 'keyword')"
        ),
    )
    .await;
    for _ in 0..2 {
        testing::execute_plain(
            &mut tx,
            &format!(
                "INSERT INTO outreach_opt_outs (organization_id, address_kind, address_hash, source, provider_message_hash)
                 VALUES ('{org}', 'phone', decode('{phone_hex}', 'hex'), 'keyword', decode(repeat('bb', 32), 'hex')),
                        ('{org}', 'email', decode('{email_hex}', 'hex'), 'link', NULL)
                 ON CONFLICT DO NOTHING"
            ),
        )
        .await;
    }
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE candidates SET email = 'new@example.org'
             WHERE organization_id = '{org}' AND business_unit_id = '{unit}' AND id = '{candidate}'"
        ),
    )
    .await;
    assert_eq!(testing::count_rows(&mut tx, "outreach_opt_outs").await, 3);
    let other_unit = testing::create_business_unit(&pool, org, "Other unit").await;
    let original =
        ats_core::repo::outreach::opt_outs(&mut tx, unit, candidate, Some(&email), Some(&hash))
            .await
            .unwrap();
    assert_eq!(original.addresses.len(), 3);
    let corrected = key.address_digest(
        org,
        ats_core::messaging::ChannelKind::Email,
        "new@example.org",
    );
    let moved =
        ats_core::repo::outreach::opt_outs(&mut tx, unit, candidate, Some(&corrected), None)
            .await
            .unwrap();
    assert!(moved.candidate.is_some());
    assert!(moved.addresses.is_empty());
    let stops = ats_core::repo::outreach::opt_outs(&mut tx, unit, candidate, None, Some(&hash))
        .await
        .unwrap();
    assert!(stops.candidate.is_some());
    assert!(stops.addresses.iter().all(|stop| stop.unit.is_none()));
    assert_eq!(stops.addresses.len(), 1);
    let other =
        ats_core::repo::outreach::opt_outs(&mut tx, other_unit, candidate, None, Some(&hash))
            .await
            .unwrap();
    assert!(other.candidate.is_none());
    assert_eq!(other.addresses.len(), 1);
    assert_eq!(
        testing::count_rows(&mut tx, "outreach_candidate_opt_outs").await,
        1
    );
    tx.commit().await.unwrap();

    let (other, _) = testing::create_organization(&pool, "other-stops").await;
    let mut tx = testing::tenant_tx(&pool, other).await;
    assert_eq!(testing::count_rows(&mut tx, "outreach_opt_outs").await, 0);
    assert_eq!(
        testing::count_rows(&mut tx, "outreach_candidate_opt_outs").await,
        0
    );
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn outreach_whatsapp_steps_require_a_readable_template() {
    use serde_json::json;

    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let valid = json!({"name":"intro","language":"en_US","parameters":["{first_name}"]});
    for (template, expected) in [
        (json!({}), false),
        (json!({"name":"intro","language":"en_US"}), false),
        (
            json!({"name":"intro","language":"en_US","parameters":[42]}),
            false,
        ),
        (json!({"name":"","language":"en_US","parameters":[]}), false),
        (
            json!({"name":"intro","language":"en_US","parameters":[],"extra":true}),
            false,
        ),
        (valid, true),
    ] {
        let steps = json!([{"id":uuid::Uuid::new_v4(),"wait_days":0,"channel":"whatsapp",
            "whatsapp_template":template}]);
        let accepted: bool = sqlx::query_scalar("SELECT outreach_steps_valid($1)")
            .bind(&steps)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(accepted, expected, "{template}");
    }
}

#[tokio::test]
async fn outreach_tables_force_tenant_isolation() {
    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let tables = sqlx::query_scalar::<_, String>(
        "SELECT c.relname::text FROM pg_class c
         JOIN pg_policy p ON p.polrelid = c.oid
         WHERE c.relnamespace = 'public'::regnamespace
           AND c.relrowsecurity AND c.relforcerowsecurity
           AND p.polname = 'tenant_isolation'
           AND c.relname IN ('candidate_sourcing_profiles', 'job_prospects',
                             'outreach_sequences', 'outreach_link_key_revocations', 'outreach_enrollments',
                             'outreach_messages', 'outreach_opt_outs', 'outreach_candidate_opt_outs')
         ORDER BY c.relname",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        tables,
        [
            "candidate_sourcing_profiles",
            "job_prospects",
            "outreach_candidate_opt_outs",
            "outreach_enrollments",
            "outreach_link_key_revocations",
            "outreach_messages",
            "outreach_opt_outs",
            "outreach_sequences",
        ]
    );
}

#[test]
fn outreach_enrollment_uses_all_parameters_without_exposing_values() {
    use ats_core::outreach::{Channel, Step, WhatsAppTemplate, render::Facts};
    let step = Step {
        id: Default::default(),
        channel: Channel::Whatsapp,
        wait_days: 0,
        body: None,
        subject: None,
        whatsapp_template: Some(WhatsAppTemplate {
            name: "intro".into(),
            language: "en_US".into(),
            parameters: vec![
                "{first_name}".into(),
                "{current_title}".into(),
                "{skill}".into(),
                "{headline|Hello}".into(),
            ],
        }),
    };
    let facts = Facts {
        full_name: "Private Name",
        ..Default::default()
    };
    let missing = ats_core::outreach::render::missing_facts(&[step], &facts).unwrap();
    assert_eq!(missing.len(), 2);
    assert_eq!(missing[0].placeholder, "current_title");
    assert_eq!(missing[1].placeholder, "skill");
    assert_eq!(missing[0].step_id, missing[1].step_id);
}

#[test]
fn outreach_attestation_is_localized_for_every_pack() {
    use ats_core::country_packs::{NoticeLocale, outreach::PACKS};
    for pack in PACKS {
        let english = pack.contact_attestation(NoticeLocale::parse("en-US").unwrap());
        let portuguese = pack.contact_attestation(NoticeLocale::parse("pt-BR").unwrap());
        assert!(english.contains("agreed") && portuguese.contains("concordou"));
        assert!(!english.contains(['{', '}']) && !portuguese.contains(['{', '}']));
    }
}

#[tokio::test]
async fn outreach_enrollment_indexes_cover_active_owners_and_provider_digests() {
    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let indexes: Vec<String> = sqlx::query_scalar(
        "SELECT indexdef FROM pg_indexes WHERE schemaname='public'
          AND tablename IN ('outreach_enrollments','outreach_messages')
          AND indexdef LIKE 'CREATE UNIQUE INDEX% WHERE %' ORDER BY indexname",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(indexes.len(), 4);
    for (index, columns, predicate) in [
        (
            &indexes[0],
            "organization_id, business_unit_id, candidate_id",
            "active",
        ),
        (
            &indexes[1],
            "organization_id, email_hash",
            "email_hash IS NOT NULL",
        ),
        (
            &indexes[2],
            "organization_id, phone_hash",
            "phone_hash IS NOT NULL",
        ),
        (
            &indexes[3],
            "organization_id, channel, direction, provider_message_hash",
            "provider_message_hash IS NOT NULL",
        ),
    ] {
        assert!(
            index.contains(columns) && index.contains(predicate),
            "{index}"
        );
    }
    assert!(indexes[..3].iter().all(|index| index.contains("active")));
}
