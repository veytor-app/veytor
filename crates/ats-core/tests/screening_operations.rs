//! Cancelling a session, and what a contact correction does to sessions and grants
//! (async screening spec §6.1, §6.2, §7.5).

mod screening_support;

use ats_core::auth::OrgRole;
use ats_core::candidates::{CandidateDraft, ValidationContext, validate};
use ats_core::country_packs::{CountryCode, NoticeLocale, Purpose};
use ats_core::ids::{BusinessUnitId, CandidateId, ConsentId};
use ats_core::messaging::ChannelKind;
use ats_core::messaging::operations::{OperationError, cancel, confirm_recipient};
use ats_core::messaging::view::{self, Session};
use ats_core::privacy::ExportAudience;
use ats_core::privacy::audit::Actor;
use ats_core::privacy::consents::{ConsentAction, ConsentRecord, ConsentSource, NoticeIdentity};
use ats_core::privacy::registry::{CandidateRef, CurrentKeys, PROVIDERS};
use ats_core::repo;
use ats_core::testing::{self, tenant_tx};
use jiff::Timestamp;
use screening_support::{Fixture, RecordingQueue};
use uuid::Uuid;

async fn started() -> (Fixture, Uuid) {
    let fixture = Fixture::new().await;
    fixture.sms_account().await;
    let application = fixture.application("a@example.test").await;
    fixture.questions(application).await;
    let started = fixture
        .start(
            &RecordingQueue::default(),
            application,
            ChannelKind::Sms,
            true,
        )
        .await
        .unwrap();
    (fixture, started.session)
}

async fn set_phone(fixture: &Fixture, phone: &str) {
    set_contacts(fixture, "a@example.test", phone).await;
}

async fn set_contacts(fixture: &Fixture, email: &str, phone: &str) {
    write_contacts(fixture, email, phone, false).await;
}

/// `keep`: the write keeps the candidate's last activity and retention date.
async fn write_contacts(fixture: &Fixture, email: &str, phone: &str, keep: bool) {
    let candidate = CandidateId::from_uuid(fixture.uuid("SELECT id FROM candidates").await);
    let keys = testing::digest_keys();
    let valid = validate(
        CandidateDraft {
            full_name: "Candidate".to_owned(),
            email: Some(email.to_owned()),
            phone: Some(phone.to_owned()),
            phone_country_code: None,
            tax_id: None,
            linkedin_url: None,
            country_code: None,
            postal_code: None,
            locale: None,
        },
        &ValidationContext {
            organization: fixture.org,
            unit_country: CountryCode::parse("US").unwrap(),
            keys: &keys,
        },
    )
    .unwrap();
    let at = "2026-02-02T09:00:00Z".parse().unwrap();
    let mut tx = tenant_tx(&fixture.pool, fixture.org).await;
    let dates = (!keep).then_some(repo::candidates::Dates {
        last_activity_at: at,
        retention_until: at,
    });
    repo::candidates::update_dated(&mut tx, &keys, fixture.unit, candidate, &valid, dates, at)
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
}

/// A grant of `purpose`, evidenced by a message of the only session when `source` is screening.
async fn grant(fixture: &Fixture, purpose: Purpose, source: ConsentSource) {
    grant_at(fixture, purpose, source, "2026-02-01T10:00:00Z").await;
}

async fn grant_at(fixture: &Fixture, purpose: Purpose, source: ConsentSource, at: &str) {
    let message = fixture
        .uuid("SELECT id FROM messaging_messages LIMIT 1")
        .await;
    let candidate = CandidateId::from_uuid(fixture.uuid("SELECT id FROM candidates").await);
    let evidence = match source {
        ConsentSource::Screening => message.to_string(),
        _ => "a@b.test".to_owned(),
    };
    let record = ConsentRecord {
        id: ConsentId::new(),
        business_unit_id: fixture.unit,
        candidate_id: candidate,
        purpose,
        action: ConsentAction::Granted,
        notice: NoticeIdentity {
            pack: "us".to_owned(),
            version: 1,
            locale: NoticeLocale::EnUs,
            sha256: "0".repeat(64),
        },
        source,
        evidence_message_id: Some(evidence),
        expires_at: None,
        occurred_at: at.parse().unwrap(),
    };
    let mut tx = tenant_tx(&fixture.pool, fixture.org).await;
    repo::privacy_consents::append(&mut tx, &record)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn state(fixture: &Fixture) -> String {
    fixture
        .text(
            "SELECT status || ' ' || coalesce(end_reason, '-') || ' '
                 || (recipient_unverified_at IS NOT NULL)::text FROM messaging_sessions",
        )
        .await
}

async fn latest(fixture: &Fixture, purpose: &str) -> String {
    fixture
        .text(&format!(
            "SELECT action || ' ' || source FROM privacy_consents WHERE purpose = '{purpose}'
             ORDER BY occurred_at DESC LIMIT 1"
        ))
        .await
}

async fn cancel_in(
    fixture: &Fixture,
    unit: BusinessUnitId,
    session: Uuid,
) -> Result<(), OperationError> {
    let mut tx = tenant_tx(&fixture.pool, fixture.org).await;
    let now = "2026-02-02T10:00:00Z".parse().unwrap();
    cancel(&mut tx, unit, session, Actor::User(fixture.user), None, now).await?;
    tx.commit().await.unwrap();
    Ok(())
}

async fn confirm(fixture: &Fixture, session: Uuid) -> Result<(), OperationError> {
    let mut tx = tenant_tx(&fixture.pool, fixture.org).await;
    let now = "2026-02-02T11:00:00Z".parse().unwrap();
    confirm_recipient(
        &mut tx,
        fixture.unit,
        session,
        Actor::User(fixture.user),
        None,
        now,
    )
    .await?;
    tx.commit().await.unwrap();
    Ok(())
}

#[tokio::test]
async fn cancel_ends_an_open_session_once() {
    let (fixture, session) = started().await;
    let elsewhere = cancel_in(&fixture, BusinessUnitId::new(), session).await;
    assert!(matches!(elsewhere, Err(OperationError::NotFound)));

    cancel_in(&fixture, fixture.unit, session).await.unwrap();

    assert_eq!(state(&fixture).await, "expired cancelled false");
    assert_eq!(
        fixture
            .text("SELECT delivery_status || ' ' || outcome_code FROM messaging_messages")
            .await,
        "skipped session_ended"
    );
    assert_eq!(
        fixture
            .count(
                "SELECT count(*) FROM audit_logs
                 WHERE action IN ('screening.cancelled', 'screening.status_changed')"
            )
            .await,
        2
    );
    let again = cancel_in(&fixture, fixture.unit, session).await;
    assert!(matches!(again, Err(OperationError::Conflict)));
}

#[tokio::test]
async fn a_correction_that_keeps_the_activity_ends_the_session_at_the_time_of_the_write() {
    let (fixture, _) = started().await;
    let activity = "SELECT last_activity_at::text || ' ' || retention_until::text FROM candidates";
    let before = fixture.text(activity).await;

    write_contacts(&fixture, "a@example.test", "+15551239999", true).await;

    assert_eq!(state(&fixture).await, "expired recipient_changed true");
    assert_eq!(
        fixture
            .count(
                "SELECT count(*) FROM messaging_sessions
                 WHERE ended_at = '2026-02-02T09:00:00Z'"
            )
            .await,
        1
    );
    assert_eq!(fixture.text(activity).await, before);
}

#[tokio::test]
async fn a_corrected_phone_ends_the_session_withdraws_its_grants_and_quarantines_it() {
    let (fixture, session) = started().await;
    grant(&fixture, Purpose::AiScoring, ConsentSource::Screening).await;
    grant(&fixture, Purpose::InterviewRecording, ConsentSource::Portal).await;

    set_phone(&fixture, "+15551239999").await;

    assert_eq!(state(&fixture).await, "expired recipient_changed true");
    assert_eq!(latest(&fixture, "ai_scoring").await, "withdrawn screening");
    assert_eq!(
        latest(&fixture, "interview_recording").await,
        "granted portal"
    );

    // A correction back lifts nothing.
    set_phone(&fixture, screening_support::PHONE).await;
    assert_eq!(state(&fixture).await, "expired recipient_changed true");

    confirm(&fixture, session).await.unwrap();
    assert_eq!(state(&fixture).await, "expired recipient_changed false");
    assert_eq!(latest(&fixture, "ai_scoring").await, "withdrawn screening");
    assert_eq!(
        fixture
            .count(
                "SELECT count(*) FROM messaging_sessions
                 WHERE recipient_confirmed -> 'by' ->> 'kind' = 'user'"
            )
            .await,
        1
    );
    let again = confirm(&fixture, session).await;
    assert!(matches!(again, Err(OperationError::Conflict)));
}

#[tokio::test]
async fn a_correction_reaches_a_session_that_already_ended() {
    let (fixture, session) = started().await;
    grant(&fixture, Purpose::AiScoring, ConsentSource::Screening).await;
    cancel_in(&fixture, fixture.unit, session).await.unwrap();

    set_phone(&fixture, "+15551239999").await;

    assert_eq!(state(&fixture).await, "expired cancelled true");
    assert_eq!(latest(&fixture, "ai_scoring").await, "withdrawn screening");
}

/// Stores an inbound answer of the only session.
async fn answered(fixture: &Fixture, body: &str) {
    fixture
        .run(&format!(
            "INSERT INTO messaging_messages
                 (id, organization_id, business_unit_id, session_id, candidate_id, channel,
                  direction, role, turn, content_kind, body, received_at, created_at, updated_at)
             SELECT gen_random_uuid(), organization_id, business_unit_id, id, candidate_id,
                 channel, 'inbound', 'answer', 2, 'text', '{body}', now(), now(), now()
             FROM messaging_sessions"
        ))
        .await;
}

async fn read(fixture: &Fixture, session: Uuid, reveals: bool) -> Session {
    let mut tx = tenant_tx(&fixture.pool, fixture.org).await;
    view::session(&mut tx, fixture.unit, session, reveals)
        .await
        .unwrap()
        .unwrap()
}

fn bodies(session: &Session) -> Vec<(&str, bool)> {
    session
        .timeline
        .iter()
        .map(|entry| (entry.direction.as_str(), entry.body.is_some()))
        .collect()
}

#[tokio::test]
async fn a_read_hides_what_the_viewer_or_the_quarantine_does_not_allow() {
    let (fixture, session) = started().await;
    answered(&fixture, "Because.").await;

    let full = read(&fixture, session, true).await;
    assert_eq!(bodies(&full), [("outbound", true), ("inbound", true)]);
    assert!(full.timeline[1].sender_unverified);
    assert!(!full.timeline[0].sender_unverified);
    assert_eq!(full.header.status, "initiated");
    assert_eq!(full.questions.len(), 1);

    // A viewer who does not see every PII field gets no candidate text.
    let masked = read(&fixture, session, false).await;
    assert_eq!(bodies(&masked), [("outbound", true), ("inbound", false)]);

    set_phone(&fixture, "+15551239999").await;
    let quarantined = read(&fixture, session, true).await;
    assert!(quarantined.header.recipient_unverified);
    assert_eq!(
        bodies(&quarantined),
        [("outbound", false), ("inbound", false)]
    );
}

#[tokio::test]
async fn a_read_stays_in_its_unit_and_lists_an_application() {
    let (fixture, session) = started().await;
    let application = fixture.uuid("SELECT id FROM applications").await;
    let mut tx = tenant_tx(&fixture.pool, fixture.org).await;
    let elsewhere = view::session(&mut tx, BusinessUnitId::new(), session, true)
        .await
        .unwrap();
    assert!(elsewhere.is_none());
    let listed = view::list(&mut tx, fixture.unit, application)
        .await
        .unwrap();
    assert_eq!(listed.unwrap().len(), 1);
    let unknown = view::list(&mut tx, fixture.unit, Uuid::new_v4())
        .await
        .unwrap();
    assert!(unknown.is_none());
}

#[tokio::test]
async fn a_corrected_email_ends_the_open_email_session_and_a_phone_change_does_not() {
    let fixture = Fixture::new().await;
    let application = fixture.application("a@example.test").await;
    fixture.questions(application).await;
    fixture
        .start(
            &RecordingQueue::default(),
            application,
            ChannelKind::Email,
            false,
        )
        .await
        .unwrap();

    set_phone(&fixture, "+15551239999").await;
    assert_eq!(state(&fixture).await, "initiated - false");

    set_contacts(&fixture, "other@example.test", "+15551239999").await;
    assert_eq!(state(&fixture).await, "expired recipient_changed true");
}

#[tokio::test]
async fn a_correction_after_an_opt_out_withdraws_the_sessions_grants_only() {
    for portal_after in [false, true] {
        let (fixture, _) = started().await;
        grant(&fixture, Purpose::AiScoring, ConsentSource::Screening).await;
        grant(
            &fixture,
            Purpose::InterviewRecording,
            ConsentSource::Screening,
        )
        .await;
        if portal_after {
            grant_at(
                &fixture,
                Purpose::AiScoring,
                ConsentSource::Portal,
                "2026-02-01T11:00:00Z",
            )
            .await;
        }
        fixture
            .run("UPDATE messaging_sessions SET status = 'opted_out', ended_at = now()")
            .await;

        set_phone(&fixture, "+15551239999").await;

        assert_eq!(state(&fixture).await, "opted_out - true");
        let scoring = if portal_after {
            "granted portal"
        } else {
            "withdrawn screening"
        };
        assert_eq!(latest(&fixture, "ai_scoring").await, scoring);
        assert_eq!(
            latest(&fixture, "interview_recording").await,
            "withdrawn screening"
        );
    }
}

/// The screening section of the candidate's export, for the portal and for staff.
async fn exports(fixture: &Fixture) -> [String; 2] {
    let candidate = CandidateId::from_uuid(fixture.uuid("SELECT id FROM candidates").await);
    let at: Timestamp = "2026-02-02T12:00:00Z".parse().unwrap();
    let (_, portal) = testing::insert_portal_session(
        &fixture.pool,
        fixture.org,
        fixture.unit,
        candidate,
        "a@example.test",
        at,
    )
    .await;
    let clock = ats_core::ai::ManualClock::new(at);
    let portal = ats_core::portal::sessions::authenticate(
        &fixture.pool,
        &testing::digest_keys(),
        &portal,
        &clock,
    )
    .await
    .unwrap()
    .unwrap();
    let user = testing::insert_user(
        &fixture.pool,
        fixture.org,
        &format!("staff-{}@example.test", Uuid::new_v4()),
        OrgRole::Owner,
        None,
    )
    .await;
    let token = testing::insert_session(&fixture.pool, fixture.org, user, at).await;
    let (_, staff) = ats_core::auth::sessions::resolve(&fixture.pool, &token, at)
        .await
        .unwrap()
        .unwrap();
    let reference = CandidateRef {
        business_unit_id: fixture.unit,
        candidate_id: candidate,
        at,
    };
    let provider = PROVIDERS
        .iter()
        .find(|provider| provider.tables().contains(&"messaging_sessions"))
        .unwrap();
    let mut out = Vec::new();
    for audience in [
        ExportAudience::Candidate(portal),
        ExportAudience::Staff(staff.unwrap()),
    ] {
        let mut tx = tenant_tx(&fixture.pool, fixture.org).await;
        let section = provider
            .export(&mut tx, &reference, &audience, &CurrentKeys::default())
            .await
            .unwrap();
        out.push(serde_json::to_string(&section["screenings"]).unwrap());
    }
    out.try_into().unwrap()
}

#[tokio::test]
async fn both_exports_hide_the_wrong_recipients_answers_until_confirmed() {
    let (fixture, session) = started().await;
    answered(&fixture, "answer-canary").await;

    set_phone(&fixture, "+15551239999").await;
    for export in exports(&fixture).await {
        assert!(export.contains("\"recipient_unverified\":true"), "{export}");
        assert!(!export.contains("answer-canary"), "{export}");
    }

    confirm(&fixture, session).await.unwrap();
    for export in exports(&fixture).await {
        assert!(export.contains("answer-canary"), "{export}");
    }
}
