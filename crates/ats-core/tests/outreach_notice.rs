use ats_core::{
    db,
    ids::UserId,
    outreach::keys::LinkKeys,
    privacy::notice::{NoticeState, NoticeStatus},
    repo::{
        candidates::CreatedBy,
        outreach::{self, Facts, ProfileWrite, notice},
        privacy_notice,
    },
    testing::{self, TestDatabase},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use jiff::Timestamp;

fn keys(current: &str) -> LinkKeys {
    LinkKeys::from_lookup(&|name| match name {
        "OUTREACH_LINK_KEY_ID" => Some(current.to_owned()),
        "OUTREACH_LINK_KEY" => Some(STANDARD.encode([if current == "k1" { 1 } else { 2 }; 32])),
        "OUTREACH_LINK_KEYS_PREVIOUS" if current == "k2" => {
            Some(format!("k1:{}", STANDARD.encode([1; 32])))
        }
        _ => None,
    })
    .unwrap()
    .unwrap()
}

#[tokio::test]
async fn revocation_waits_for_the_uncommitted_claim_and_wins_in_both_result_orders() {
    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    for accepted_first in [false, true] {
        let (org, candidate) = import(
            &pool,
            if accepted_first {
                "accepted"
            } else {
                "inflight"
            },
        )
        .await;
        let old = keys("k1");
        let rotated = keys("k2");
        let identity = testing::digest_keys();
        let hash = testing::screening_hash_key();
        let mut tx = testing::tenant_tx(&pool, org).await;
        let send = notice::claim(&mut tx, candidate, &old.current, &hash)
            .await
            .unwrap()
            .unwrap();
        if accepted_first {
            tx.commit().await.unwrap();
            let mut result = testing::tenant_tx(&pool, org).await;
            assert!(
                notice::accept(&mut result, &send, &hash, &identity, 1)
                    .await
                    .unwrap()
            );
            tx = result;
        }
        let pid = testing::backend_pid(&mut tx).await;
        let mut revoke = testing::tenant_tx(&pool, org).await;
        let revoker = testing::backend_pid(&mut revoke).await;
        let next = rotated.clone();
        let task = tokio::spawn(async move {
            notice::revoke(&mut revoke, &next, "k1").await.unwrap();
            revoke.commit().await.unwrap();
        });
        testing::until_someone_waits_on(&pool, pid).await;
        let waiting:bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_locks WHERE pid=$1 AND locktype='advisory' AND NOT granted)")
            .bind(revoker).fetch_one(&pool).await.unwrap();
        assert!(waiting);
        tx.commit().await.unwrap();
        task.await.unwrap();
        let mut tx = testing::tenant_tx(&pool, org).await;
        assert!(
            !notice::accept(&mut tx, &send, &hash, &identity, 1)
                .await
                .unwrap()
        );
        assert_eq!(
            notice::gate(&mut tx, candidate, &identity).await.unwrap(),
            notice::Gate::Pending
        );
        assert!(
            notice::claim(&mut tx, candidate, &old.current, &hash)
                .await
                .unwrap()
                .is_none()
        );
        let replacement = notice::claim(&mut tx, candidate, &rotated.current, &hash)
            .await
            .unwrap()
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = testing::tenant_tx(&pool, org).await;
        let id = ats_core::outreach::inbound_email::notice_id(
            &rotated.current,
            replacement.id,
            "example.org",
        );
        if accepted_first {
            tx.commit().await.unwrap();
            notice::bounce(&pool, &rotated, &hash, &id, "wrong@example.org")
                .await
                .unwrap();
            tx = testing::tenant_tx(&pool, org).await;
        } else {
            tx.commit().await.unwrap();
            notice::bounce(&pool, &rotated, &hash, &id, "ada@example.org")
                .await
                .unwrap();
            tx = testing::tenant_tx(&pool, org).await;
        }
        assert_eq!(
            notice::accept(&mut tx, &replacement, &hash, &identity, 2)
                .await
                .unwrap(),
            accepted_first
        );
        if accepted_first {
            assert_eq!(
                notice::gate(&mut tx, candidate, &identity).await.unwrap(),
                notice::Gate::Given
            );
            tx.commit().await.unwrap();
            notice::bounce(&pool, &rotated, &hash, &id, "ada@example.org")
                .await
                .unwrap();
            tx = testing::tenant_tx(&pool, org).await;
        }
        assert_eq!(
            notice::gate(&mut tx, candidate, &identity).await.unwrap(),
            notice::Gate::Pending
        );
        assert!(
            notice::claim(&mut tx, candidate, &rotated.current, &hash)
                .await
                .unwrap()
                .is_none()
        );
        tx.commit().await.unwrap();
    }
}

#[test]
fn relay_authenticates_exact_bytes_and_routes_only_signed_notice_ids() {
    use ats_core::outreach::inbound_email::{
        GenericJson, InboundEmailEvent, InboundEmailSource, notice_id, verify_notice_id,
    };
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    let body = br#"{"type":"bounce","original_message_id":"x","recipient":"a@example.org","permanent":true}"#;
    let sign = |secret: &[u8]| {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret).unwrap();
        mac.update(body);
        format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
    };
    let secret = "a".repeat(32);
    let adapter = |value: &str| GenericJson::from_lookup(&|_| Some(value.into()));
    assert!(adapter(&secret[..31]).is_err());
    let enabled = adapter(&secret).unwrap();
    let signature = sign(secret.as_bytes());
    assert!(enabled.verify(Some(signature.as_bytes()), body));
    assert!(!enabled.verify(Some(signature.as_bytes()), b"{}"));
    assert!(matches!(
        enabled.parse(body).unwrap().as_slice(),
        [InboundEmailEvent::Bounce {
            permanent: true,
            ..
        }]
    ));
    assert!(enabled.parse(b"{}").is_err());
    for disabled in [
        GenericJson::from_lookup(&|_| None).unwrap(),
        adapter("").unwrap(),
    ] {
        assert!(!disabled.verify(Some(sign(b"").as_bytes()), body));
        assert!(!disabled.verify(None, body));
        assert!(!disabled.verify(Some(signature.as_bytes()), body));
    }
    let original = keys("k1");
    let id = uuid::Uuid::new_v4();
    let message = notice_id(&original.current, id, "example.org");
    assert_eq!(verify_notice_id(&keys("k2"), &message), Some((id, "k1")));
    assert!(verify_notice_id(&keys("k2"), &message.replace("n.", "m.")).is_none());
    assert!(
        verify_notice_id(
            &keys("k2"),
            &message.replace(&id.to_string(), &uuid::Uuid::new_v4().to_string())
        )
        .is_none()
    );
}

async fn import(
    pool: &sqlx::PgPool,
    slug: &str,
) -> (ats_core::ids::OrganizationId, ats_core::ids::CandidateId) {
    let (org, unit) = testing::create_organization(pool, slug).await;
    let now = Timestamp::now();
    let user = UserId::new();
    let candidate =
        testing::insert_candidate(pool, org, unit, user, "Ada", "ada@example.org", now).await;
    let mut tx = testing::tenant_tx(pool, org).await;
    let due = ats_core::outreach::notice_deadline(now);
    privacy_notice::put(
        &mut tx,
        unit,
        candidate,
        &NoticeState {
            status: Some(NoticeStatus::Pending),
            due_at: Some(due),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    outreach::save_profile(
        &mut tx,
        unit,
        candidate,
        ProfileWrite {
            facts: &Facts::default(),
            basis: None,
            due_at: Some(due),
            by: CreatedBy::User(user),
            at: now,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    (org, candidate)
}

#[tokio::test]
async fn imported_notice_is_scheduled_and_sent_once_with_its_signed_message_id() {
    use ats_core::{
        ai::clock::ManualClock, email::RecordingEmailSender, privacy::notice::Dispatcher,
    };
    use std::sync::Arc;
    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, candidate) = import(&pool, "delivery").await;
    let input = notice::Input {
        organization_id: org.as_uuid(),
        candidate_id: candidate.as_uuid(),
    };
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM underway.task WHERE task_queue_name=$1 AND input->'step_input'=$2",
    )
    .bind(notice::QUEUE)
    .bind(serde_json::to_value(input).unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count, 1);
    let sender = Arc::new(RecordingEmailSender::new());
    let clock = Arc::new(ManualClock::new(Timestamp::now()));
    let worker = notice::Backstop {
        pool: pool.clone(),
        clock: clock.clone(),
        email: Some(Dispatcher {
            pool: pool.clone(),
            clock,
            sender: sender.clone(),
            keys: testing::digest_keys(),
            public_origin: "https://ats.example.org".into(),
            trusted_origins: vec![],
            recovery_origin: None,
        }),
        hash: Some(testing::screening_hash_key()),
        links: Some(keys("k1")),
        domain: Some("example.org".into()),
        phone: None,
    };
    let (a, b) = tokio::join!(worker.deliver(input), worker.deliver(input));
    a.unwrap();
    b.unwrap();
    let sent = sender.sent();
    assert_eq!(sent.len(), 1);
    let (id, key) = ats_core::outreach::inbound_email::verify_notice_id(
        worker.links.as_ref().unwrap(),
        &sent[0].message_id,
    )
    .unwrap();
    assert_eq!(key, "k1");
    assert_eq!(sent[0].email.idempotency_key().as_str(), id.to_string());
    let mut tx = testing::tenant_tx(&pool, org).await;
    assert_eq!(
        notice::gate(&mut tx, candidate, &testing::digest_keys())
            .await
            .unwrap(),
        notice::Gate::Given
    );
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn gate_checks_the_covered_address_even_after_an_import_attaches() {
    use ats_core::{candidates::identity::ProofKind, privacy::notice::NoticeOutcome};
    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "notice-gate").await;
    let user = UserId::new();
    let now = Timestamp::now();
    let candidate =
        testing::insert_candidate(&pool, org, unit, user, "Ada", "ada@example.org", now).await;
    let mut tx = testing::tenant_tx(&pool, org).await;
    let keys = testing::digest_keys();
    let address = |email: &str| {
        Some((
            "email".into(),
            keys.proof_key_digest(org, ProofKind::Email, email),
        ))
    };
    for attached in [false, true] {
        if attached {
            outreach::save_profile(
                &mut tx,
                unit,
                candidate,
                ProfileWrite {
                    facts: &Facts::default(),
                    basis: None,
                    due_at: None,
                    by: CreatedBy::User(user),
                    at: now,
                },
            )
            .await
            .unwrap();
        }
        for (status, covered, expected) in [
            (None, None, notice::Gate::Given),
            (Some(NoticeStatus::Recorded), None, notice::Gate::Given),
            (Some(NoticeStatus::Pending), None, notice::Gate::Pending),
            (
                Some(NoticeStatus::Sent),
                address("old@example.org"),
                notice::Gate::Pending,
            ),
            (
                Some(NoticeStatus::Sent),
                address("ada@example.org"),
                notice::Gate::Given,
            ),
            (
                Some(NoticeStatus::Undelivered),
                None,
                notice::Gate::NotGiven,
            ),
            (Some(NoticeStatus::Ambiguous), None, notice::Gate::NotGiven),
        ] {
            let state = NoticeState {
                status,
                outcome: match status {
                    Some(NoticeStatus::Sent | NoticeStatus::Ambiguous) => {
                        Some(NoticeOutcome::Email)
                    }
                    Some(NoticeStatus::Undelivered) => Some(NoticeOutcome::ChannelUnavailable),
                    _ => None,
                },
                at: matches!(status, Some(NoticeStatus::Sent | NoticeStatus::Recorded))
                    .then_some(now),
                due_at: status.map(|_| outreach::notice_deadline(now)),
                address: covered,
                legacy_redelivery: status == Some(NoticeStatus::Pending),
                ..Default::default()
            };
            privacy_notice::put(&mut tx, unit, candidate, &state)
                .await
                .unwrap();
            assert_eq!(
                notice::gate(&mut tx, candidate, &keys).await.unwrap(),
                expected,
                "{status:?}"
            );
        }
    }
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn imported_notice_recovers_lost_tasks_and_distinguishes_recipient_rejections() {
    use ats_core::{
        ai::clock::ManualClock,
        email::{EmailError, RecordingEmailSender, RejectionCause},
        privacy::notice::Dispatcher,
    };
    use std::sync::Arc;
    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let sender = Arc::new(RecordingEmailSender::new());
    let clock = Arc::new(ManualClock::new(Timestamp::now()));
    let worker = notice::Backstop {
        pool: pool.clone(),
        clock: clock.clone(),
        email: Some(Dispatcher {
            pool: pool.clone(),
            clock,
            sender: sender.clone(),
            keys: testing::digest_keys(),
            public_origin: "https://ats.example.org".into(),
            trusted_origins: vec![],
            recovery_origin: None,
        }),
        hash: Some(testing::screening_hash_key()),
        links: Some(keys("k1")),
        domain: Some("example.org".into()),
        phone: None,
    };
    for (slug, cause, expected) in [
        ("retry", RejectionCause::Other, notice::Gate::Pending),
        (
            "recipient",
            RejectionCause::Recipient,
            notice::Gate::NotGiven,
        ),
    ] {
        let (org, candidate) = import(&pool, slug).await;
        let input = notice::Input {
            organization_id: org.as_uuid(),
            candidate_id: candidate.as_uuid(),
        };
        let mut tx = testing::tenant_tx(&pool, org).await;
        let unit = ats_core::ids::BusinessUnitId::from_uuid(
            sqlx::query_scalar(
                "SELECT business_unit_id FROM candidates WHERE organization_id=$1 AND id=$2",
            )
            .bind(org.as_uuid())
            .bind(candidate.as_uuid())
            .fetch_one(tx.conn())
            .await
            .unwrap(),
        );
        let due = Timestamp::now()
            .checked_add(jiff::SignedDuration::from_minutes(30))
            .unwrap();
        sqlx::query("UPDATE candidate_sourcing_profiles SET privacy_notice_due_at=to_timestamp($3::float8/1000000)
            WHERE organization_id=$1 AND candidate_id=$2")
            .bind(org.as_uuid()).bind(candidate.as_uuid()).bind(due.as_microsecond()).execute(tx.conn()).await.unwrap();
        privacy_notice::put(
            &mut tx,
            unit,
            candidate,
            &NoticeState {
                due_at: Some(due),
                status: Some(NoticeStatus::Pending),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let payload = serde_json::to_value(input).unwrap();
        sqlx::query(
            "DELETE FROM underway.task WHERE task_queue_name=$1 AND input->'step_input'=$2",
        )
        .bind(notice::QUEUE)
        .bind(&payload)
        .execute(&pool)
        .await
        .unwrap();
        worker.sweep().await.unwrap();
        worker.sweep().await.unwrap();
        let count:i64 = sqlx::query_scalar("SELECT count(*) FROM underway.task WHERE task_queue_name=$1 AND input->'step_input'=$2")
            .bind(notice::QUEUE).bind(&payload).fetch_one(&pool).await.unwrap();
        assert_eq!(count, 1);
        sender.fail_next(EmailError::Rejected {
            permanent: true,
            cause,
        });
        worker.deliver(input).await.unwrap();
        let mut tx = testing::tenant_tx(&pool, org).await;
        assert_eq!(
            notice::gate(&mut tx, candidate, &testing::digest_keys())
                .await
                .unwrap(),
            expected
        );
        tx.commit().await.unwrap();
        worker.deliver(input).await.unwrap();
        assert_eq!(sender.sent().len(), 1);
    }
}
