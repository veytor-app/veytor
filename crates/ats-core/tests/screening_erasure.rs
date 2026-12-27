//! The erasure of a candidate who allowed AI review in a screening session (consent spec §7.6,
//! ADR 0004 §7 step 3), against PostgreSQL. A `screening` row's evidence is the ID of the message
//! that made the choice, so the withdrawal an erasure writes must carry the grant's own.

mod screening_support;

use std::time::Duration;

use ats_core::country_packs::{CountryPackRegistry, Purpose};
use ats_core::ids::{CandidateId, ChannelAccountId, ConsentId, PortalSessionId};
use ats_core::messaging::ChannelKind;
use ats_core::messaging::inbound::{Account, Content, InboundEvent, Services, receive};
use ats_core::messaging::routing::{self, CallerScope, Unavailable};
use ats_core::messaging::start::{Services as StartServices, Start, StartError, Started, start};
use ats_core::privacy::consents::{ConsentAction, ConsentRecord, ConsentSource};
use ats_core::privacy::erasure::{Erasure, ErasureReceipt, ErasureStatus, Requester};
use ats_core::privacy::registry::CandidateRef;
use ats_core::privacy::sweep;
use ats_core::repo;
use ats_core::repo::candidates::CreatedBy;
use ats_core::secret::Secret;
use ats_core::tenancy::TenantTx;
use ats_core::testing::{self, tenant_tx};
use jiff::{SignedDuration, Timestamp};
use screening_support::{Fixture, PHONE, RecordingQueue, RecordingTurns};
use serde_json::{Value, json};
use uuid::Uuid;

const PURPOSES: [Purpose; 2] = [Purpose::AiScoring, Purpose::InterviewRecording];
const PORTAL_EVIDENCE: &str = "link@ats.veytor.test";
fn portal_session() -> PortalSessionId {
    PortalSessionId::from_uuid(Uuid::from_u128(1))
}

#[derive(Debug, Clone, Copy)]
enum By {
    Staff,
    Portal,
    Retention,
}

const EVERY_REQUESTER: [By; 3] = [By::Staff, By::Portal, By::Retention];

fn at(value: &str) -> Timestamp {
    value.parse().unwrap()
}

fn erased_at() -> Timestamp {
    at("2026-02-02T09:00:00Z")
}

fn requester(fixture: &Fixture, by: By) -> Requester {
    match by {
        By::Staff => Requester::Staff(fixture.user),
        By::Portal => Requester::Candidate {
            session_id: portal_session(),
            evidence_message_id: PORTAL_EVIDENCE.to_owned(),
        },
        By::Retention => Requester::Retention,
    }
}

/// The erasure service, with a legal hold of `hold_days` in every country.
fn erasure(fixture: &Fixture, hold_days: u32) -> Erasure {
    let erasure = Erasure::new(fixture.pool.clone(), fixture.digest_keys.clone());
    let profile: fn(_) -> _ = match hold_days {
        0 => |country| {
            let mut profile = CountryPackRegistry::privacy_profile(country);
            profile.legal_hold_days = 0;
            profile
        },
        _ => |country| {
            let mut profile = CountryPackRegistry::privacy_profile(country);
            profile.legal_hold_days = 30;
            profile
        },
    };
    erasure.with_test_profiles(profile)
}

/// A candidate whose `1`, sent from an enrolled number through the inbound path, granted both
/// purposes.
async fn allowed_ai_review() -> (Fixture, CandidateId) {
    let fixture = Fixture::new().await;
    fixture.whatsapp_account().await;
    let application = fixture.application("a@example.test").await;
    fixture.questions(application).await;
    fixture
        .run("UPDATE jobs SET location_country_code = 'BR'")
        .await;
    fixture
        .run(
            "UPDATE candidates SET phone_enrolled_at = now(),
                 phone_enrollment_seq = nextval('identity_order_seq')",
        )
        .await;
    let delivery = RecordingQueue::default();
    fixture
        .start(&delivery, application, ChannelKind::Whatsapp, true)
        .await
        .unwrap();
    let account = Account {
        id: ChannelAccountId::from_uuid(
            fixture
                .uuid("SELECT id FROM messaging_channel_accounts")
                .await,
        ),
        channel: ChannelKind::Whatsapp,
        verification_revision: 1,
    };

    // The opening is sent, under the provider ID the choice answers.
    let opening = fixture.uuid("SELECT id FROM messaging_messages").await;
    let hash =
        fixture
            .hash_key
            .message_id_digest(fixture.org, account.channel, account.id, "opening-1");
    let mut tx = fixture.begin().await;
    sqlx::query(
        "UPDATE messaging_messages SET delivery_status = 'sent',
             first_claimed_at = '2026-02-01T09:00:05Z', provider_message_hash = $2
         WHERE id = $1",
    )
    .bind(opening)
    .bind(&hash[..])
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("UPDATE messaging_sessions SET status = 'awaiting_consent'")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let turns = RecordingTurns::default();
    let services = Services {
        hash_key: &fixture.hash_key,
        delivery: &delivery,
        turns: &turns,
        page_key: &fixture.page_key,
        resumes: testing::resumes::unread_hooks(),
    };
    let received_at = at("2026-02-01T09:02:00Z");
    let mut tx = tenant_tx(&fixture.pool, fixture.org).await;
    receive(
        &mut tx,
        &services,
        account,
        InboundEvent {
            sender: Secret::new(PHONE.to_owned()),
            provider_message_id: Secret::new("choice".to_owned()),
            received_at,
            precision: Duration::from_secs(1),
            content: Content::Text(Secret::new("1".to_owned())),
            context_id: Some(Secret::new("opening-1".to_owned())),
            button_payload: None,
        },
        received_at,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let candidate = CandidateId::from_uuid(fixture.uuid("SELECT id FROM candidates").await);
    assert_eq!(
        fixture
            .count(
                "SELECT count(*) FROM privacy_consents
                 WHERE source = 'screening' AND action = 'granted'"
            )
            .await,
        2
    );
    (fixture, candidate)
}

async fn erase(
    fixture: &Fixture,
    erasure: &Erasure,
    candidate: CandidateId,
    by: By,
    at: Timestamp,
) -> ErasureReceipt {
    erasure.prepare().await.unwrap();
    let mut tx = tenant_tx(&fixture.pool, fixture.org).await;
    let reference = CandidateRef {
        business_unit_id: fixture.unit,
        candidate_id: candidate,
        at,
    };
    let receipt = erasure
        .erase(&mut tx, &reference, requester(fixture, by), None)
        .await
        .unwrap_or_else(|error| panic!("{by:?}: {error:?}"));
    tx.commit().await.unwrap();
    receipt
}

async fn latest(fixture: &Fixture, candidate: CandidateId, purpose: Purpose) -> ConsentRecord {
    let mut tx = tenant_tx(&fixture.pool, fixture.org).await;
    let row = repo::privacy_consents::latest(&mut tx, fixture.unit, candidate, purpose)
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    row
}

async fn append(fixture: &Fixture, record: &ConsentRecord) {
    let mut tx = tenant_tx(&fixture.pool, fixture.org).await;
    repo::privacy_consents::append(&mut tx, record)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn withdrawals(fixture: &Fixture) -> i64 {
    fixture
        .count("SELECT count(*) FROM privacy_consents WHERE action = 'withdrawn'")
        .await
}

fn assert_withdraws(withdrawal: &ConsentRecord, grant: &ConsentRecord) {
    assert_eq!(withdrawal.action, ConsentAction::Withdrawn);
    assert_eq!(withdrawal.source, ConsentSource::Screening);
    assert_eq!(withdrawal.notice, grant.notice);
    assert_eq!(withdrawal.evidence_message_id, grant.evidence_message_id);
}

/// One `consent.withdrawn` audit row per purpose, naming who erased the candidate and, on the
/// portal path, their session.
async fn assert_withdrawals_audited(fixture: &Fixture, candidate: CandidateId, by: By) {
    let (actor, session) = match by {
        By::Staff => (json!({ "kind": "user", "id": fixture.user }), Value::Null),
        By::Portal => (
            json!({ "kind": "candidate", "id": candidate }),
            json!(portal_session()),
        ),
        By::Retention => (json!({ "kind": "system", "id": null }), Value::Null),
    };
    let mut tx = fixture.begin().await;
    let rows: Vec<(Value, Value)> = sqlx::query_as(
        "SELECT actor, details FROM audit_logs
         WHERE action = 'consent.withdrawn' AND subject->>'id' = $1
         ORDER BY details->>'purpose'",
    )
    .bind(candidate.as_uuid().to_string())
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let written: Vec<_> = rows
        .iter()
        .map(|(actor, details)| (actor, &details["portal_session_id"]))
        .collect();
    assert_eq!(written, [(&actor, &session); 2], "{by:?}");
}

/// The candidate is anonymized and the content of the screening is gone.
async fn assert_erased(fixture: &Fixture) {
    assert_eq!(
        fixture
            .count("SELECT count(*) FROM candidates WHERE anonymized_at IS NULL")
            .await,
        0
    );
    assert_eq!(
        fixture
            .count("SELECT count(*) FROM messaging_messages WHERE body IS NOT NULL")
            .await,
        0
    );
    assert_eq!(
        fixture
            .count(
                "SELECT count(*) FROM messaging_sessions
                 WHERE recipient_address IS NOT NULL OR address_hash IS NOT NULL"
            )
            .await,
        0
    );
}

#[tokio::test]
async fn every_requester_erases_a_candidate_who_allowed_ai_review() {
    for by in EVERY_REQUESTER {
        let (fixture, candidate) = allowed_ai_review().await;
        let mut grants = Vec::new();
        for purpose in PURPOSES {
            grants.push(latest(&fixture, candidate, purpose).await);
        }
        let erasure = erasure(&fixture, 0);
        match by {
            By::Retention => {
                fixture
                    .run("UPDATE candidates SET retention_until = '2026-02-02T00:00:00Z'")
                    .await;
                let report = sweep::sweep_organization(&erasure, fixture.org, erased_at())
                    .await
                    .unwrap();
                assert_eq!(
                    (report.retention_anonymized, report.skipped_candidates),
                    (1, 0),
                    "{report:?}"
                );
            }
            By::Staff | By::Portal => {
                let receipt = erase(&fixture, &erasure, candidate, by, erased_at()).await;
                assert_eq!(receipt.status, ErasureStatus::Completed);
                // A repeated erasure answers the original receipt and writes nothing.
                let later = erased_at() + SignedDuration::from_hours(1);
                assert_eq!(
                    erase(&fixture, &erasure, candidate, by, later).await,
                    receipt
                );
            }
        }

        assert_erased(&fixture).await;
        assert_eq!(withdrawals(&fixture).await, 2, "{by:?}");
        assert_withdrawals_audited(&fixture, candidate, by).await;
        for (purpose, grant) in PURPOSES.into_iter().zip(&grants) {
            assert_withdraws(&latest(&fixture, candidate, purpose).await, grant);
        }
    }
}

#[tokio::test]
async fn under_a_legal_hold_both_consents_end_at_once_and_the_sweep_completes_the_erasure() {
    for by in [By::Staff, By::Portal] {
        let (fixture, candidate) = allowed_ai_review().await;
        let grant = latest(&fixture, candidate, Purpose::AiScoring).await;
        let erasure = erasure(&fixture, 30);

        let receipt = erase(&fixture, &erasure, candidate, by, erased_at()).await;

        assert_eq!(receipt.status, ErasureStatus::Scheduled);
        assert_eq!(withdrawals(&fixture).await, 2);
        assert_withdraws(
            &latest(&fixture, candidate, Purpose::AiScoring).await,
            &grant,
        );
        let due = receipt.execute_after.unwrap();
        let report = sweep::sweep_organization(&erasure, fixture.org, due)
            .await
            .unwrap();
        assert_eq!(
            (report.scheduled_erasures, report.skipped_candidates),
            (1, 0)
        );
        assert_erased(&fixture).await;
        assert_eq!(withdrawals(&fixture).await, 2);
        // The sweep that completes the erasure adds no withdrawal, so the rows keep who asked.
        assert_withdrawals_audited(&fixture, candidate, by).await;
    }
}

#[tokio::test]
async fn a_purpose_already_withdrawn_in_the_portal_is_left_as_it_is() {
    let (fixture, candidate) = allowed_ai_review().await;
    let recording = latest(&fixture, candidate, Purpose::InterviewRecording).await;
    let scoring = latest(&fixture, candidate, Purpose::AiScoring).await;
    append(
        &fixture,
        &ConsentRecord {
            id: ConsentId::new(),
            action: ConsentAction::Withdrawn,
            source: ConsentSource::Portal,
            evidence_message_id: Some(PORTAL_EVIDENCE.to_owned()),
            expires_at: None,
            occurred_at: scoring.occurred_at + SignedDuration::from_secs(1),
            ..scoring
        },
    )
    .await;

    let erasure = erasure(&fixture, 0);
    let receipt = erase(&fixture, &erasure, candidate, By::Staff, erased_at()).await;

    assert_eq!(receipt.status, ErasureStatus::Completed);
    assert_erased(&fixture).await;
    assert_eq!(withdrawals(&fixture).await, 2);
    assert_withdraws(
        &latest(&fixture, candidate, Purpose::InterviewRecording).await,
        &recording,
    );
}

/// Each source's grant can be withdrawn by each requester: the table rejects a withdrawal whose
/// evidence does not fit its source.
#[tokio::test]
async fn every_source_and_requester_writes_a_withdrawal_the_ledger_accepts() {
    let (fixture, screened) = allowed_ai_review().await;
    let template = latest(&fixture, screened, Purpose::AiScoring).await;
    let erasure = erasure(&fixture, 0);
    for source in ConsentSource::ALL {
        for by in EVERY_REQUESTER {
            let candidate = testing::insert_candidate(
                &fixture.pool,
                fixture.org,
                fixture.unit,
                fixture.user,
                "Candidate",
                &format!("{}@example.test", Uuid::new_v4().simple()),
                at("2026-01-01T09:00:00Z"),
            )
            .await;
            let evidence = match source {
                ConsentSource::Screening => Some(Uuid::new_v4().to_string()),
                ConsentSource::Portal | ConsentSource::ApplicationForm => {
                    Some("grant@ats.veytor.test".to_owned())
                }
                ConsentSource::StaffRecorded => None,
            };
            let grant = ConsentRecord {
                id: ConsentId::new(),
                candidate_id: candidate,
                source,
                evidence_message_id: evidence.clone(),
                expires_at: None,
                ..template.clone()
            };
            append(&fixture, &grant).await;

            erase(&fixture, &erasure, candidate, by, erased_at()).await;

            let withdrawal = latest(&fixture, candidate, Purpose::AiScoring).await;
            assert_eq!(withdrawal.action, ConsentAction::Withdrawn);
            assert_eq!(withdrawal.source, source);
            let expected = match (source, by) {
                (ConsentSource::Screening, _) => evidence,
                (_, By::Portal) => Some(PORTAL_EVIDENCE.to_owned()),
                (_, By::Staff | By::Retention) => None,
            };
            assert_eq!(
                withdrawal.evidence_message_id, expected,
                "{source:?} {by:?}"
            );
        }
    }
}

/// The open screening of the candidate ended as a staff cancel ends one, and nothing waits to
/// be sent.
async fn assert_screening_cancelled(fixture: &Fixture, by: By) {
    assert_eq!(
        fixture
            .text(
                "SELECT string_agg(status || ' ' || coalesce(end_reason, ''), ',')
                 FROM messaging_sessions"
            )
            .await,
        "expired cancelled",
        "{by:?}"
    );
    assert_eq!(
        fixture
            .count(
                "SELECT count(*) FROM messaging_messages
                 WHERE delivery_status IN ('pending', 'sending')"
            )
            .await,
        0,
        "{by:?}"
    );
    let actor = match by {
        By::Staff => "user",
        By::Portal => "candidate",
        By::Retention => "system",
    };
    for action in ["screening.cancelled", "screening.status_changed"] {
        let written = fixture
            .count(&format!(
                "SELECT count(*) FROM audit_logs
                 WHERE action = '{action}' AND actor ->> 'kind' = '{actor}'
                     AND xmin = (SELECT xmin FROM privacy_requests)"
            ))
            .await;
        assert_eq!(written, 1, "{action} {by:?}");
    }
}

#[tokio::test]
async fn scheduling_an_erasure_ends_the_open_screening_of_the_candidate() {
    for by in [By::Staff, By::Portal] {
        let (fixture, candidate) = allowed_ai_review().await;
        assert!(
            fixture
                .count("SELECT count(*) FROM messaging_messages WHERE delivery_status = 'pending'")
                .await
                > 0
        );

        let receipt = erase(&fixture, &erasure(&fixture, 30), candidate, by, erased_at()).await;

        assert_eq!(receipt.status, ErasureStatus::Scheduled);
        assert_screening_cancelled(&fixture, by).await;
    }
}

#[tokio::test]
async fn scheduling_an_erasure_skips_the_closing_of_a_screening_that_has_ended() {
    let (fixture, candidate) = allowed_ai_review().await;
    fixture
        .run(
            "UPDATE messaging_sessions SET status = 'completed', ended_at = now(),
                 reply_due_at = NULL",
        )
        .await;

    erase(
        &fixture,
        &erasure(&fixture, 30),
        candidate,
        By::Staff,
        erased_at(),
    )
    .await;

    assert_eq!(
        fixture
            .count("SELECT count(*) FROM messaging_messages WHERE delivery_status = 'pending'")
            .await,
        0
    );
    assert_eq!(
        fixture.text("SELECT status FROM messaging_sessions").await,
        "completed"
    );
}

/// A candidate with a phone number who can be screened by SMS, under a legal hold.
async fn screenable() -> (Fixture, Uuid, CandidateId) {
    let fixture = Fixture::new().await;
    fixture.sms_account().await;
    let application = fixture.application("a@example.test").await;
    fixture.questions(application).await;
    fixture
        .run("UPDATE candidates SET last_activity_at = '2026-02-01T00:00:00Z'")
        .await;
    let candidate =
        CandidateId::from_uuid(fixture.uuid("SELECT candidate_id FROM applications").await);
    (fixture, application, candidate)
}

async fn start_in(
    tx: &mut TenantTx,
    fixture: &Fixture,
    application: Uuid,
) -> Result<Started, StartError> {
    let queue = RecordingQueue::default();
    let services = StartServices {
        hash_key: Some(&fixture.hash_key),
        digest_keys: &fixture.digest_keys,
        queue: &queue,
    };
    let input = Start {
        application,
        channel: Some(ChannelKind::Sms),
        contact_attestation: true,
        started_by: CreatedBy::User(fixture.user),
        scope: CallerScope::Organization,
        served: ChannelKind::ALL.to_vec(),
        trace_id: None,
        at: erased_at(),
    };
    start(tx, &services, fixture.unit, input).await
}

async fn schedule_in(tx: &mut TenantTx, fixture: &Fixture, candidate: CandidateId) {
    let reference = CandidateRef {
        business_unit_id: fixture.unit,
        candidate_id: candidate,
        at: erased_at(),
    };
    let receipt = erasure(fixture, 30)
        .erase(tx, &reference, requester(fixture, By::Staff), None)
        .await
        .unwrap();
    assert_eq!(receipt.status, ErasureStatus::Scheduled);
}

#[tokio::test]
async fn an_erasure_that_waits_for_a_start_ends_the_session_it_opened() {
    let (fixture, application, candidate) = screenable().await;
    let mut starting = tenant_tx(&fixture.pool, fixture.org).await;
    start_in(&mut starting, &fixture, application)
        .await
        .unwrap();

    let holder = testing::backend_pid(&mut starting).await;
    let scheduling = async {
        let mut tx = tenant_tx(&fixture.pool, fixture.org).await;
        schedule_in(&mut tx, &fixture, candidate).await;
        tx.commit().await.unwrap();
    };
    let release = async {
        testing::until_someone_waits_on(&fixture.pool, holder).await;
        starting.commit().await.unwrap();
    };
    tokio::join!(scheduling, release);

    assert_screening_cancelled(&fixture, By::Staff).await;
}

#[tokio::test]
async fn a_start_that_waits_for_a_scheduling_erasure_is_refused() {
    let (fixture, application, candidate) = screenable().await;
    let mut scheduling = tenant_tx(&fixture.pool, fixture.org).await;
    schedule_in(&mut scheduling, &fixture, candidate).await;

    let holder = testing::backend_pid(&mut scheduling).await;
    let starting = async {
        let mut tx = tenant_tx(&fixture.pool, fixture.org).await;
        start_in(&mut tx, &fixture, application).await
    };
    let release = async {
        testing::until_someone_waits_on(&fixture.pool, holder).await;
        scheduling.commit().await.unwrap();
    };
    let (outcome, ()) = tokio::join!(starting, release);

    assert!(
        matches!(
            &outcome,
            Err(StartError::ChannelUnavailable(reasons))
                if reasons == &[(ChannelKind::Sms, Unavailable::Unavailable)]
        ),
        "{outcome:?}"
    );
    assert_eq!(
        fixture
            .count("SELECT count(*) FROM messaging_sessions")
            .await,
        0
    );
}

#[tokio::test]
async fn the_channels_of_a_scheduled_erasure_are_unavailable_for_that_candidate_only() {
    let (fixture, application, candidate) = screenable().await;
    // The unit holds one candidate per number.
    fixture
        .run("UPDATE candidates SET phone = '+14155550199'")
        .await;
    let other = fixture.application("b@example.test").await;
    let mut tx = tenant_tx(&fixture.pool, fixture.org).await;
    schedule_in(&mut tx, &fixture, candidate).await;
    tx.commit().await.unwrap();

    for (application, scheduled) in [(application, true), (other, false)] {
        let mut tx = tenant_tx(&fixture.pool, fixture.org).await;
        let routes = routing::channels(
            &mut tx,
            Some(&fixture.hash_key),
            fixture.unit,
            application,
            &CallerScope::Organization,
            &ChannelKind::ALL,
        )
        .await
        .unwrap()
        .unwrap();
        let reasons: Vec<Option<Unavailable>> =
            routes.iter().map(routing::Route::unavailable).collect();
        if scheduled {
            assert!(
                reasons
                    .iter()
                    .all(|reason| *reason == Some(Unavailable::Unavailable)),
                "{reasons:?}"
            );
        } else {
            assert_eq!(reasons, [None, None]);
        }
    }
}
