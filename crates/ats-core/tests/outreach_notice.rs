use ats_core::{
    db,
    ids::UserId,
    outreach::keys::LinkKeys,
    privacy::notice::{NoticeState, NoticeStatus},
    queue::NoStageEntry,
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
                notice::accept(&mut result, &send, &hash, &identity, 1, &NoStageEntry)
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
            !notice::accept(&mut tx, &send, &hash, &identity, 1, &NoStageEntry)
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
            notice::accept(&mut tx, &replacement, &hash, &identity, 2, &NoStageEntry)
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

/// ATS-009 S1 criterion 11: the relay compares no signature in variable time.
#[test]
fn the_relay_verification_uses_no_equality_operator() {
    let relay = include_str!("../src/outreach/inbound_email.rs");
    let start = relay
        .find("impl InboundEmailSource for GenericJson")
        .unwrap();
    let end = relay.find("fn notice_mac").unwrap();
    let verification = &relay[start..end];
    assert!(verification.contains("verify_signature("));
    for source in [
        verification,
        include_str!("../src/messaging/adapters/whatsapp_signature.rs"),
    ] {
        for operator in ["==", "!="] {
            assert!(!source.contains(operator), "{operator}");
        }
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
    import_at(pool, slug, Timestamp::now()).await
}

async fn import_at(
    pool: &sqlx::PgPool,
    slug: &str,
    now: Timestamp,
) -> (ats_core::ids::OrganizationId, ats_core::ids::CandidateId) {
    let (org, unit) = testing::create_organization(pool, slug).await;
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
    let created = Timestamp::now();
    let (org, candidate) = import_at(&pool, "delivery", created).await;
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
            clock: clock.clone(),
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
        stages: std::sync::Arc::new(NoStageEntry),
    };
    worker.deliver(input).await.unwrap();
    assert!(sender.sent().is_empty());
    clock.set(
        ats_core::outreach::notice_deadline(created)
            .checked_sub(jiff::SignedDuration::from_hours(168))
            .unwrap(),
    );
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
                due_at: status.map(|_| ats_core::outreach::notice_deadline(now)),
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
            clock: clock.clone(),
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
        stages: std::sync::Arc::new(NoStageEntry),
    };
    for (slug, cause, expected) in [
        ("retry", RejectionCause::Other, notice::Gate::Pending),
        (
            "recipient",
            RejectionCause::Recipient,
            notice::Gate::NotGiven,
        ),
    ] {
        let created = Timestamp::now()
            .checked_sub(jiff::SignedDuration::from_hours(26 * 24))
            .unwrap();
        let (org, candidate) = import_at(&pool, slug, created).await;
        let input = notice::Input {
            organization_id: org.as_uuid(),
            candidate_id: candidate.as_uuid(),
        };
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
        if cause == RejectionCause::Other {
            clock.advance(std::time::Duration::from_secs(60));
        }
        worker.deliver(input).await.unwrap();
        assert_eq!(sender.sent().len(), 1);
    }

    use ats_core::ai::clock::Clock;
    for (slug, early) in [
        ("bounce-before-result", true),
        ("bounce-after-result", false),
    ] {
        let created = Timestamp::now();
        clock.set(created);
        let (org, candidate) = import_at(&pool, slug, created).await;
        let input = notice::Input {
            organization_id: org.as_uuid(),
            candidate_id: candidate.as_uuid(),
        };
        let mut tx = testing::tenant_tx(&pool, org).await;
        notice::expedite(&mut tx, candidate).await.unwrap();
        tx.commit().await.unwrap();
        clock.advance(std::time::Duration::from_secs(1));
        let bounce = async || {
            let id = sender.sent().last().unwrap().message_id.clone();
            notice::bounce_at(
                &pool,
                worker.links.as_ref().unwrap(),
                worker.hash.as_ref().unwrap(),
                &id,
                "ada@example.org",
                clock.now(),
            )
            .await
            .unwrap();
        };
        worker
            .deliver_with_hook(input, async |point| {
                if early && point == notice::DeliveryBoundary::ProviderResult {
                    bounce().await;
                }
            })
            .await
            .unwrap();
        if !early {
            bounce().await;
        }
        let window = ats_core::outreach::notice_deadline(created)
            .checked_sub(jiff::SignedDuration::from_hours(168))
            .unwrap();
        let scheduled = || async {
            testing::system_scalar(&pool, &format!("SELECT (extract(epoch FROM privacy_notice_scheduled_at)*1000000)::bigint::text
                FROM candidate_sourcing_profiles WHERE organization_id='{org}' AND candidate_id='{candidate}'"))
                .await.unwrap().parse::<i64>().unwrap()
        };
        assert_eq!(scheduled().await, window.as_microsecond());
        let payload = serde_json::to_value(input).unwrap();
        sqlx::query(
            "DELETE FROM underway.task WHERE task_queue_name=$1 AND input->'step_input'=$2",
        )
        .bind(notice::QUEUE)
        .bind(&payload)
        .execute(&pool)
        .await
        .unwrap();
        let queued = || async {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM underway.task WHERE task_queue_name=$1 AND input->'step_input'=$2")
                .bind(notice::QUEUE).bind(&payload).fetch_one(&pool).await.unwrap()
        };
        clock.set(
            window
                .checked_sub(jiff::SignedDuration::from_secs(1))
                .unwrap(),
        );
        worker.sweep().await.unwrap();
        assert_eq!(queued().await, 0);
        worker.deliver(input).await.unwrap();
        assert_eq!(scheduled().await, window.as_microsecond());
        clock.set(window);
        worker.sweep().await.unwrap();
        assert_eq!(queued().await, 1);
        worker.deliver(input).await.unwrap();
        let mut tx = testing::tenant_tx(&pool, org).await;
        assert_eq!(
            notice::gate(&mut tx, candidate, &testing::digest_keys())
                .await
                .unwrap(),
            notice::Gate::NotGiven
        );
        tx.commit().await.unwrap();
    }
    let sent_before_deadline_checks = sender.sent().len();
    let created = Timestamp::now();
    let due = ats_core::outreach::notice_deadline(created);
    for (slug, retry) in [("expired", false), ("late-retry", true)] {
        let (org, candidate) = import_at(&pool, slug, created).await;
        let input = notice::Input {
            organization_id: org.as_uuid(),
            candidate_id: candidate.as_uuid(),
        };
        if retry {
            clock.set(
                due.checked_sub(jiff::SignedDuration::from_hours(1))
                    .unwrap(),
            );
            sender.fail_next(EmailError::Rejected {
                permanent: false,
                cause: RejectionCause::Other,
            });
            worker.deliver(input).await.unwrap();
        }
        clock.set(due);
        worker.deliver(input).await.unwrap();
        assert_eq!(sender.sent().len(), sent_before_deadline_checks);
        let mut tx = testing::tenant_tx(&pool, org).await;
        assert_eq!(
            notice::gate(&mut tx, candidate, &testing::digest_keys())
                .await
                .unwrap(),
            notice::Gate::NotGiven
        );
        tx.commit().await.unwrap();
    }
    clock.set(created);
    let (org, candidate) = import_at(&pool, "deadline-at-authorization", created).await;
    let input = notice::Input {
        organization_id: org.as_uuid(),
        candidate_id: candidate.as_uuid(),
    };
    clock.set(due.checked_sub(jiff::SignedDuration::from_secs(1)).unwrap());
    worker
        .deliver_with_hook(input, async |boundary| {
            if boundary == notice::DeliveryBoundary::Claimed {
                clock.set(due);
            }
        })
        .await
        .unwrap();
    assert_eq!(sender.sent().len(), sent_before_deadline_checks);
    let mut tx = testing::tenant_tx(&pool, org).await;
    assert_eq!(
        notice::gate(&mut tx, candidate, &testing::digest_keys())
            .await
            .unwrap(),
        notice::Gate::NotGiven
    );
    tx.commit().await.unwrap();
    clock.set(created);
    for (slug, stale) in [("expedited", false), ("stale", true)] {
        let (org, candidate) = import_at(&pool, slug, created).await;
        let mut tx = testing::tenant_tx(&pool, org).await;
        notice::expedite(&mut tx, candidate).await.unwrap();
        if stale {
            notice::claim(
                &mut tx,
                candidate,
                &worker.links.as_ref().unwrap().current,
                &testing::screening_hash_key(),
            )
            .await
            .unwrap()
            .unwrap();
        }
        tx.commit().await.unwrap();
        let input = notice::Input {
            organization_id: org.as_uuid(),
            candidate_id: candidate.as_uuid(),
        };
        let payload = serde_json::to_value(input).unwrap();
        sqlx::query(
            "DELETE FROM underway.task WHERE task_queue_name=$1 AND input->'step_input'=$2",
        )
        .bind(notice::QUEUE)
        .bind(&payload)
        .execute(&pool)
        .await
        .unwrap();
        clock.set(
            created
                .checked_add(jiff::SignedDuration::from_hours(2))
                .unwrap(),
        );
        worker.sweep().await.unwrap();
        worker.sweep().await.unwrap();
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM underway.task WHERE task_queue_name=$1 AND input->'step_input'=$2").bind(notice::QUEUE).bind(&payload).fetch_one(&pool).await.unwrap();
        assert_eq!(count, if stale { 0 } else { 1 });
        worker.deliver(input).await.unwrap();
        let mut tx = testing::tenant_tx(&pool, org).await;
        assert_eq!(
            notice::gate(&mut tx, candidate, &testing::digest_keys())
                .await
                .unwrap(),
            if stale {
                notice::Gate::NotGiven
            } else {
                notice::Gate::Given
            }
        );
        tx.commit().await.unwrap();
        clock.set(created);
    }
}

#[tokio::test]
async fn committed_claim_and_result_barriers_fence_corrections_erasure_and_supersession() {
    use ats_core::{
        ai::ManualClock,
        candidates::{
            Activity,
            write::{self, Change, Controller, Writer},
        },
        email::RecordingEmailSender,
        privacy::{
            erasure::{Erasure, Requester},
            notice::Dispatcher,
            registry::CandidateRef,
        },
        repo::outreach::notice::DeliveryBoundary,
    };
    use std::sync::Arc;
    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let now = Timestamp::now();
    for (slug, boundary) in [
        ("correct-before", DeliveryBoundary::Claimed),
        ("correct-after", DeliveryBoundary::ProviderResult),
        ("erase", DeliveryBoundary::Claimed),
        ("supersede", DeliveryBoundary::Claimed),
        ("revoke", DeliveryBoundary::ProviderResult),
    ] {
        let (org, candidate) = import_at(&pool, slug, now).await;
        let user = testing::insert_user(
            &pool,
            org,
            "owner@example.org",
            ats_core::auth::OrgRole::Owner,
            None,
        )
        .await;
        let input = notice::Input {
            organization_id: org.as_uuid(),
            candidate_id: candidate.as_uuid(),
        };
        let mailpit = testing::mailpit::Mailpit::from_env();
        let smtp = ats_core::email::SmtpSender::new(
            &mailpit.smtp_settings(),
            ats_core::email::Mailbox::new("notices@example.org").unwrap(),
        )
        .unwrap();
        let sender = Arc::new(RecordingEmailSender::new());
        let clock = Arc::new(ManualClock::new(now));
        let mut worker = notice::Backstop {
            pool: pool.clone(),
            clock: clock.clone(),
            hash: Some(testing::screening_hash_key()),
            links: Some(keys("k1")),
            domain: Some("example.org".into()),
            phone: None,
            stages: std::sync::Arc::new(NoStageEntry),
            email: Some(Dispatcher {
                pool: pool.clone(),
                clock: clock.clone(),
                sender: Arc::new(NoticeMail {
                    smtp,
                    recording: sender.clone(),
                }),
                keys: testing::digest_keys(),
                public_origin: "https://ats.example.org".into(),
                trusted_origins: vec![],
                recovery_origin: None,
            }),
        };
        let mut tx = testing::tenant_tx(&pool, org).await;
        notice::expedite(&mut tx, candidate).await.unwrap();
        tx.commit().await.unwrap();
        clock.advance(std::time::Duration::from_secs(1));
        worker.deliver_with_hook(input,async |point| {
            if point != boundary {return;}
            let mut tx=testing::tenant_tx(&pool,org).await;
            let identity=testing::digest_keys();
            let unit=ats_core::ids::BusinessUnitId::from_uuid(testing::system_scalar(&pool,&format!("SELECT business_unit_id::text FROM candidates WHERE organization_id='{org}' AND id='{candidate}'")).await.unwrap().parse().unwrap());
            let current=ats_core::repo::candidates::get_for_update(&mut tx,unit,candidate).await.unwrap().unwrap();
            match slug {
                "erase" => {
                    let receipt = Erasure::new(pool.clone(),identity).erase(&mut tx,&CandidateRef{business_unit_id:unit,candidate_id:candidate,at:now.checked_add(jiff::SignedDuration::from_hours(24*365*3)).unwrap()},Requester::Staff(user),None).await.unwrap();
                    assert!(receipt.erased_at.is_some());
                }
                "supersede" => {
                    ats_core::privacy::notice::record(&mut tx,unit,candidate,ats_core::privacy::audit::ReceivedVia::InPerson,now,&ats_core::privacy::notice::AuditContext{actor:ats_core::privacy::audit::Actor::User(user),trace_id:None},now,&NoStageEntry).await.unwrap();
                }
                "revoke" => {notice::revoke(&mut tx,&keys("k2"),"k1").await.unwrap();}
                _ => {
                    let stored=current.fields().unwrap();
                    let changed=ats_core::candidates::ValidCandidate{email:Some("new@example.org".into()),..stored.clone()};
                    write::update(&mut tx,&Writer{keys:&identity,unit,actor:ats_core::privacy::audit::Actor::User(user),trace_id:None,at:now,code_channel:false,email:true,public_origin:Some("https://ats.example.org"),deliver_notice:None},Change{current:&current,stored:&stored,fields:&changed,preferences:None,controller:Controller{country_code:"US",retention_days:None},activity:Activity::Keep,resumes:None}).await.unwrap();
                }
            }
            tx.commit().await.unwrap();
        }).await.unwrap();
        let before = sender.sent();
        assert_eq!(
            before.len(),
            usize::from(boundary == DeliveryBoundary::ProviderResult),
            "{slug}"
        );
        if slug == "revoke" {
            worker.links = Some(keys("k2"));
        }
        let mut tx = testing::tenant_tx(&pool, org).await;
        let gate = notice::gate(&mut tx, candidate, &testing::digest_keys())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            gate,
            match slug {
                "erase" => notice::Gate::NotGiven,
                "supersede" => notice::Gate::Given,
                _ => notice::Gate::Pending,
            }
        );
        clock.advance(std::time::Duration::from_secs(1));
        worker.deliver(input).await.unwrap();
        let sent = sender.sent();
        if matches!(slug, "erase" | "supersede") {
            assert!(sent.is_empty());
            continue;
        }
        assert_eq!(sent.len(), before.len() + 1, "{slug}");
        let last = sent.last().unwrap();
        assert_eq!(
            last.email.to()[0].address(),
            if slug == "revoke" {
                "ada@example.org"
            } else {
                "new@example.org"
            }
        );
        let received = mailpit
            .find_by_message_id(&last.message_id, std::time::Duration::from_secs(10))
            .await;
        assert_eq!(received.to[0].address, last.email.to()[0].address());
        assert!(received.header("List-Unsubscribe").is_empty());
        let (_, key) = ats_core::outreach::inbound_email::verify_notice_id(
            worker.links.as_ref().unwrap(),
            &last.message_id,
        )
        .unwrap();
        assert_eq!(key, if slug == "revoke" { "k2" } else { "k1" });
        let mut tx = testing::tenant_tx(&pool, org).await;
        assert_eq!(
            notice::gate(&mut tx, candidate, &testing::digest_keys())
                .await
                .unwrap(),
            notice::Gate::Given
        );
        let unit = ats_core::ids::BusinessUnitId::from_uuid(
            testing::system_scalar(&pool, &format!("SELECT business_unit_id::text FROM candidates WHERE organization_id='{org}' AND id='{candidate}'"))
                .await.unwrap().parse().unwrap());
        let profile = outreach::profile(&mut tx, unit, candidate)
            .await
            .unwrap()
            .unwrap();
        let digest = testing::screening_hash_key().address_digest(
            org,
            ats_core::messaging::ChannelKind::Email,
            &received.to[0].address,
        );
        assert_eq!(profile.address_hash, Some(hex::encode(digest)));
        tx.commit().await.unwrap();
    }
}

struct NoticeMail {
    smtp: ats_core::email::SmtpSender,
    recording: std::sync::Arc<ats_core::email::RecordingEmailSender>,
}

impl ats_core::email::EmailSender for NoticeMail {
    fn send(
        &self,
        email: ats_core::email::OutboundEmail,
    ) -> ats_core::email::BoxFuture<
        '_,
        Result<ats_core::email::SentEmail, ats_core::email::EmailError>,
    > {
        Box::pin(async move {
            let sent = self.smtp.send(email.clone()).await?;
            self.recording.send(email).await?;
            Ok(sent)
        })
    }
}

/// Rejects the first send for a while, then delivers through SMTP.
struct FlakyMail {
    failed: std::sync::atomic::AtomicBool,
    smtp: ats_core::email::SmtpSender,
    delivered: std::sync::Mutex<Vec<String>>,
}

impl ats_core::email::EmailSender for FlakyMail {
    fn send(
        &self,
        email: ats_core::email::OutboundEmail,
    ) -> ats_core::email::BoxFuture<
        '_,
        Result<ats_core::email::SentEmail, ats_core::email::EmailError>,
    > {
        Box::pin(async move {
            if !self.failed.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return Err(ats_core::email::EmailError::Rejected {
                    permanent: false,
                    cause: ats_core::email::RejectionCause::Other,
                });
            }
            let sent = self.smtp.send(email.clone()).await?;
            self.delivered.lock().unwrap().push(sent.message_id.clone());
            Ok(sent)
        })
    }
}

/// ATS-009 S1 criterion 4: a transient failure is tried again before the deadline.
#[tokio::test]
async fn a_transiently_rejected_notice_is_delivered_once_before_its_deadline() {
    use ats_core::{ai::clock::ManualClock, privacy::notice::Dispatcher};
    use std::sync::Arc;
    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let created = Timestamp::now();
    let (org, candidate) = import_at(&pool, "transient", created).await;
    let input = notice::Input {
        organization_id: org.as_uuid(),
        candidate_id: candidate.as_uuid(),
    };
    let mailpit = testing::mailpit::Mailpit::from_env();
    let mail = Arc::new(FlakyMail {
        failed: Default::default(),
        smtp: ats_core::email::SmtpSender::new(
            &mailpit.smtp_settings(),
            ats_core::email::Mailbox::new("notices@example.org").unwrap(),
        )
        .unwrap(),
        delivered: Default::default(),
    });
    let due = ats_core::outreach::notice_deadline(created);
    let clock = Arc::new(ManualClock::new(
        due.checked_sub(jiff::SignedDuration::from_hours(1))
            .unwrap(),
    ));
    let worker = notice::Backstop {
        pool: pool.clone(),
        clock: clock.clone(),
        email: Some(Dispatcher {
            pool: pool.clone(),
            clock: clock.clone(),
            sender: mail.clone(),
            keys: testing::digest_keys(),
            public_origin: "https://ats.example.org".into(),
            trusted_origins: vec![],
            recovery_origin: None,
        }),
        hash: Some(testing::screening_hash_key()),
        links: Some(keys("k1")),
        domain: Some("example.org".into()),
        phone: None,
        stages: Arc::new(NoStageEntry),
    };
    worker.deliver(input).await.unwrap();
    assert!(mail.delivered.lock().unwrap().is_empty());

    clock.advance(std::time::Duration::from_secs(120));
    worker.deliver(input).await.unwrap();
    worker.deliver(input).await.unwrap();

    let delivered = mail.delivered.lock().unwrap().clone();
    assert_eq!(delivered.len(), 1);
    let received = mailpit
        .find_by_message_id(&delivered[0], std::time::Duration::from_secs(10))
        .await;
    assert_eq!(received.to[0].address, "ada@example.org");
    let mut tx = testing::tenant_tx(&pool, org).await;
    let unit = privacy_unit(&pool, org).await;
    let marker = outreach::profile(&mut tx, unit, candidate)
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(marker.via.as_deref(), Some("notice_email"));
    assert!(marker.given_at.is_some_and(|at| at < due));
    let trail = testing::snapshot(&pool, "audit_logs").await.join("\n");
    assert_eq!(trail.matches("privacy_notice.sent").count(), 1, "{trail}");
    assert!(trail.contains("\"email\""), "{trail}");
}

async fn privacy_unit(
    pool: &sqlx::PgPool,
    org: ats_core::ids::OrganizationId,
) -> ats_core::ids::BusinessUnitId {
    let id = testing::system_scalar(
        pool,
        &format!("SELECT business_unit_id::text FROM candidates WHERE organization_id='{org}'"),
    )
    .await
    .unwrap();
    ats_core::ids::BusinessUnitId::from_uuid(id.parse().unwrap())
}

/// Spec §6.7 steps 1 and 7: a refused recipient takes the phone path at once; any other
/// permanent rejection takes it when no email retry is left.
#[tokio::test]
async fn a_notice_the_email_cannot_carry_goes_by_phone_once() {
    use ats_core::candidates::identity::ProofKind;
    use ats_core::{
        ai::clock::ManualClock,
        email::{EmailError, RecordingEmailSender, RejectionCause},
        identity::{RecordingCodeChannel, notice::NoticeLane},
        privacy::notice::{Dispatcher, NoticeOutcome},
    };
    use std::sync::Arc;
    const REFUSED: EmailError = EmailError::Rejected {
        permanent: true,
        cause: RejectionCause::Recipient,
    };
    const PERMANENT: EmailError = EmailError::Rejected {
        permanent: true,
        cause: RejectionCause::Other,
    };
    const TRANSIENT: EmailError = EmailError::Rejected {
        permanent: false,
        cause: RejectionCause::Other,
    };
    #[derive(Clone, Copy, PartialEq)]
    enum When {
        /// Four days before the due date: every retry fits.
        Early,
        /// The next retry would fall on the due date.
        LastRetry,
        /// The due date passes while the provider answers.
        DuePasses,
    }
    use When::{DuePasses, Early, LastRetry};
    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    // The slug, the answer to each email attempt, when, a phone, a code channel, and whether
    // the phone message goes out.
    let cases = [
        ("refused", vec![REFUSED], Early, true, true, true),
        ("used-up", vec![PERMANENT; 6], Early, true, true, true),
        ("last-retry", vec![PERMANENT], LastRetry, true, true, true),
        ("no-phone", vec![PERMANENT], LastRetry, false, true, false),
        ("no-channel", vec![PERMANENT], LastRetry, true, false, false),
        ("refused-no-phone", vec![REFUSED], Early, false, true, false),
        ("transient", vec![TRANSIENT], LastRetry, true, true, false),
        (
            "unavailable",
            vec![EmailError::Unavailable],
            LastRetry,
            true,
            true,
            false,
        ),
        ("past-due", vec![PERMANENT], DuePasses, true, true, false),
        (
            "refused-past-due",
            vec![REFUSED],
            DuePasses,
            true,
            true,
            false,
        ),
    ];
    for (slug, answers, when, phone, code_channel, by_phone) in cases {
        let created = Timestamp::now()
            .checked_sub(jiff::SignedDuration::from_hours(26 * 24))
            .unwrap();
        let due = ats_core::outreach::notice_deadline(created);
        let (org, candidate) = import_at(&pool, slug, created).await;
        if phone {
            let number = "+5511987654321";
            let digest = testing::digest_keys().proof_key_digest(org, ProofKind::Phone, number);
            let hex: String = digest
                .as_bytes()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            testing::system_execute(
                &pool,
                &format!(
                    "UPDATE candidates SET phone='{number}', phone_digest=decode('{hex}','hex')
                     WHERE organization_id='{org}'"
                ),
            )
            .await;
        }
        let clock = Arc::new(ManualClock::new(if when == LastRetry {
            due.checked_sub(jiff::SignedDuration::from_secs(30))
                .unwrap()
        } else {
            Timestamp::now()
        }));
        let sender = Arc::new(RecordingEmailSender::new());
        let channel = Arc::new(RecordingCodeChannel::new());
        let worker = notice::Backstop {
            pool: pool.clone(),
            clock: clock.clone(),
            email: Some(Dispatcher {
                pool: pool.clone(),
                clock: clock.clone(),
                sender: sender.clone(),
                keys: testing::digest_keys(),
                public_origin: "https://ats.example.org".into(),
                trusted_origins: vec![],
                recovery_origin: None,
            }),
            hash: Some(testing::screening_hash_key()),
            links: Some(keys("k1")),
            domain: Some("example.org".into()),
            phone: code_channel.then(|| NoticeLane {
                outreach_hash: Some(testing::screening_hash_key()),
                channel: channel.clone(),
                clock: clock.clone(),
                origin: "https://ats.example.org".into(),
                stages: Arc::new(NoStageEntry),
            }),
            stages: Arc::new(NoStageEntry),
        };
        let input = notice::Input {
            organization_id: org.as_uuid(),
            candidate_id: candidate.as_uuid(),
        };
        // One more answer than the attempts, so that no attempt ever reaches Mailpit or
        // succeeds by running out of script.
        for answer in answers.iter().chain(answers.last()) {
            sender.fail_next(*answer);
        }
        let attempts = answers.len();
        for attempt in 1..=attempts {
            worker
                .deliver_with_hook(input, async |boundary| {
                    if when == DuePasses && boundary == notice::DeliveryBoundary::ProviderResult {
                        clock.set(due);
                    }
                })
                .await
                .unwrap();
            if attempt < attempts {
                assert!(channel.sent().is_empty(), "{slug}: attempt {attempt}");
                clock.advance(std::time::Duration::from_secs(1000));
            }
        }
        assert_eq!(channel.sent().len(), usize::from(by_phone), "{slug}");
        // The task runs again.
        worker.deliver(input).await.unwrap();
        assert_eq!(channel.sent().len(), usize::from(by_phone), "{slug}");
        assert!(sender.sent().is_empty(), "{slug}");
        let mut tx = testing::tenant_tx(&pool, org).await;
        let unit = privacy_unit(&pool, org).await;
        let state = privacy_notice::get(&mut tx, unit, candidate)
            .await
            .unwrap()
            .unwrap();
        let via = outreach::profile(&mut tx, unit, candidate)
            .await
            .unwrap()
            .unwrap()
            .via;
        tx.commit().await.unwrap();
        if by_phone {
            assert_eq!(via.as_deref(), Some("notice_phone"), "{slug}");
        } else {
            let expected = if slug == "unavailable" {
                assert_eq!(state.status, Some(NoticeStatus::Ambiguous), "{slug}");
                NoticeOutcome::Email
            } else {
                NoticeOutcome::ChannelUnavailable
            };
            assert_eq!(state.outcome, Some(expected), "{slug}");
            assert_eq!(via, None, "{slug}");
        }
    }
}
