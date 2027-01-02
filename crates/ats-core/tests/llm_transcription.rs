//! Transcription through the gateway (spec §7.10; ADR 0018 A5): the adapters against a mock
//! provider server, the fake, and the consent ticket around both.

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::adapters::openai::transcription_body;
use ats_core::ai::fake::{FAKE_TRANSCRIPT_COMMENT, TranscribeStep};
use ats_core::ai::ogg::opus_fixture;
use ats_core::ai::provider::ProviderTranscribeRequest;
use ats_core::ai::usage::{Operation, budget_window};
use ats_core::ai::{
    AiCallContext, AudioInput, AudioMediaType, AudioSubject, CandidateCallError, Clock,
    FakeProvider, GatewaySettings, InMemoryUsageStore, LlmError, LlmGateway, NoFurtherCheck,
    ProviderKind, RefusalReason, StaticCredentialResolver, UsageOutcome, UsageStore,
};
use ats_core::ai::{EndpointSource, ManualClock, ProviderConfig, ProviderHttp, adapter_for};
use ats_core::auth::OrgRole;
use ats_core::country_packs::Purpose;
use ats_core::db;
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId};
use ats_core::privacy::ai_audit::{self, InputComparison, NewAiAuditEntry, Weights};
use ats_core::privacy::consents::ConsentAction;
use ats_core::privacy::guard::{ConsentTicket, require_active_consent};
use ats_core::secret::Secret;
use ats_core::testing::ai_feature::append_consent;
use ats_core::testing::{self, TestDatabase};
use common::*;
use jiff::Timestamp;
use sha2::{Digest, Sha256};
use sqlx::PgPool;

const HEARD: &str = "I led the CANARY migration.\nIt took two months.";
const WEBM: &[u8] = b"\x1a\x45\xdf\xa3 a synthetic answer clip";
const JOURNEY_TITLE: &str = "Backend Engineer [[interview-script:interview-room-journey]]";
const TITLE_CANARY: &str = "ZQXTITLECANARY Engineer [[interview-script:interview-room-journey]]";

struct World {
    _db: TestDatabase,
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    candidate: CandidateId,
}

impl World {
    async fn new() -> Self {
        let test_db = TestDatabase::create().await;
        let pool = db::connect(&test_db.settings()).await.expect("connect");
        db::migrate(&pool).await.expect("migrate");
        let (org, unit) = testing::create_organization(&pool, "acme").await;
        let user = testing::insert_user(&pool, org, "owner@acme.test", OrgRole::Owner, None).await;
        let candidate = testing::insert_candidate(
            &pool,
            org,
            unit,
            user,
            "Ana Souza",
            "ana@acme.test",
            start(),
        )
        .await;
        Self {
            _db: test_db,
            pool,
            org,
            unit,
            candidate,
        }
    }

    async fn consent(&self, purpose: Purpose, action: ConsentAction, at: Timestamp) {
        append_consent(
            &self.pool,
            self.org,
            self.unit,
            self.candidate,
            purpose,
            action,
            1,
            None,
            at,
        )
        .await;
    }

    async fn ticket(&self, purpose: Purpose) -> ConsentTicket {
        self.consent(purpose, ConsentAction::Granted, start()).await;
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let proof = require_active_consent(&mut tx, self.unit, self.candidate, purpose, start())
            .await
            .expect("an active consent");
        let ticket = proof.ticket();
        tx.commit().await.unwrap();
        ticket
    }

    fn audio(&self, seconds: u32) -> AudioInput {
        AudioInput {
            organization_id: self.org,
            candidate_id: self.candidate,
            bytes: opus_fixture(seconds, &[(FAKE_TRANSCRIPT_COMMENT, HEARD)]).into(),
            media_type: AudioMediaType::Ogg,
            seconds,
            language_hint: Some("pt-BR".to_owned()),
            subject: AudioSubject::ScreeningMessage,
        }
    }

    /// One answer clip of the interview room. A browser's clip holds no text.
    fn clip(&self, job_title: &str, attempt: u16, answer: u16) -> AudioInput {
        AudioInput {
            bytes: WEBM.into(),
            media_type: AudioMediaType::Webm,
            subject: AudioSubject::InterviewTurn {
                job_title: job_title.to_owned(),
                attempt,
                answer,
            },
            ..self.audio(3)
        }
    }

    /// A screening message and an interview turn: what the gateway's rules hold for.
    fn each_subject(&self) -> [AudioInput; 2] {
        [self.audio(3), self.clip(JOURNEY_TITLE, 1, 1)]
    }

    fn ctx(&self) -> AiCallContext {
        AiCallContext {
            organization_id: self.org.as_uuid(),
            purpose: "screening.transcription",
            request_id: "job-1".to_owned(),
        }
    }

    /// A gateway with the fake, on a clock at [`start`].
    fn fake(
        &self,
        settings: GatewaySettings,
    ) -> (LlmGateway, Arc<FakeProvider>, Arc<InMemoryUsageStore>) {
        let fake = Arc::new(FakeProvider::new());
        let store = Arc::new(InMemoryUsageStore::new());
        let clock =
            Arc::new(ats_core::ai::ManualClock::new(start()).holding(Duration::from_secs(60)));
        let config = ats_core::ai::ProviderConfig {
            endpoint_source: ats_core::ai::EndpointSource::Operator,
            provider: ProviderKind::Fake,
            base_url: None,
            model: "fake-model".to_owned(),
            api_key: Default::default(),
            embedding_model: None,
            account_generation: None,
        };
        let gateway = LlmGateway::new(
            settings,
            Arc::new(StaticCredentialResolver::new(config)),
            store.clone(),
            clock as Arc<dyn Clock>,
        )
        .with_provider(fake.clone())
        .with_authorization_pool(self.pool.clone());
        (gateway, fake, store)
    }
}

#[tokio::test]
async fn a_provider_that_does_not_answer_is_given_sixty_seconds_at_most() {
    let w = World::new().await;
    let ticket = w.ticket(Purpose::InterviewRecording).await;
    for audio in w.each_subject() {
        let fake = Arc::new(FakeProvider::new());
        fake.script_transcription(TranscribeStep::Hang);
        let clock = Arc::new(ManualClock::new(start()));
        let config = ProviderConfig {
            endpoint_source: EndpointSource::Operator,
            provider: ProviderKind::Fake,
            base_url: None,
            model: "fake-model".to_owned(),
            api_key: Default::default(),
            embedding_model: None,
            account_generation: None,
        };
        let gateway = LlmGateway::new(
            GatewaySettings {
                request_timeout: Duration::from_secs(600),
                ..GatewaySettings::default()
            },
            Arc::new(StaticCredentialResolver::new(config)),
            Arc::new(InMemoryUsageStore::new()),
            clock.clone(),
        )
        .with_provider(fake)
        .with_authorization_pool(w.pool.clone());

        let err = gateway
            .transcribe_for_candidate(&w.ctx(), &ticket, audio, &NoFurtherCheck)
            .await
            .unwrap_err();

        assert!(
            matches!(
                err,
                CandidateCallError::AfterDispatch {
                    cause: LlmError::Timeout,
                    ..
                }
            ),
            "{err:?}"
        );
        assert_eq!(clock.sleeps(), vec![Duration::from_secs(60)]);
    }
}

async fn assert_no_budget_change(store: &InMemoryUsageStore, org: OrganizationId) {
    let counter = store
        .budget_counter(org.as_uuid(), budget_window(start()).0)
        .await
        .unwrap();
    assert_eq!(counter, Default::default());
}

#[tokio::test]
async fn the_fake_hears_the_opus_tags_and_the_answer_commits_without_its_text() {
    let w = World::new().await;
    let ticket = w.ticket(Purpose::InterviewRecording).await;
    let (gateway, fake, store) = w.fake(GatewaySettings::default());

    let heard = gateway
        .transcribe_for_candidate(&w.ctx(), &ticket, w.audio(3), &NoFurtherCheck)
        .await
        .unwrap();

    assert_eq!(heard.value.text, HEARD);
    assert_eq!(heard.value.language.as_deref(), Some("pt"));
    assert!(!format!("{heard:?}").contains("CANARY"));
    assert_eq!(fake.transcribe_requests().len(), 1);
    let records = store.records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].operation, Operation::Transcribe);
    assert_eq!(records[0].model.as_deref(), Some("whisper-1"));
    assert_eq!(records[0].input_tokens, 150, "50 tokens per second");
    assert_eq!(heard.sent, vec![records[0].id]);
    assert!(!format!("{records:?}").contains("CANARY"));

    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    let proof = require_active_consent(
        &mut tx,
        w.unit,
        w.candidate,
        Purpose::InterviewRecording,
        start(),
    )
    .await
    .unwrap();
    let weights = Weights::default();
    let outcome = serde_json::json!({ "length": heard.value.text.chars().count() });
    ai_audit::append(
        &mut tx,
        &proof,
        NewAiAuditEntry {
            completion: &heard,
            feature: "screening.transcription",
            prompt_version: "1",
            weights: &weights,
            outcome: &outcome,
        },
        start(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn a_ticket_of_another_purpose_candidate_or_organization_sends_nothing() {
    let w = World::new().await;
    let scoring = w.ticket(Purpose::AiScoring).await;
    let ticket = w.ticket(Purpose::InterviewRecording).await;
    let (gateway, fake, store) = w.fake(GatewaySettings::default());
    let other_candidate = AudioInput {
        candidate_id: CandidateId::new(),
        ..w.audio(3)
    };
    let other_organization = AudioInput {
        organization_id: OrganizationId::new(),
        ..w.audio(3)
    };

    let turn = w.clip(JOURNEY_TITLE, 1, 1);
    let other_candidates_turn = AudioInput {
        candidate_id: CandidateId::new(),
        ..turn.clone()
    };
    let other_organizations_turn = AudioInput {
        organization_id: OrganizationId::new(),
        ..turn.clone()
    };

    for (ticket, audio) in [
        (&scoring, w.audio(3)),
        (&ticket, other_candidate),
        (&ticket, other_organization),
        (&scoring, turn),
        (&ticket, other_candidates_turn),
        (&ticket, other_organizations_turn),
    ] {
        let err = gateway
            .transcribe_for_candidate(&w.ctx(), ticket, audio, &NoFurtherCheck)
            .await
            .unwrap_err();
        assert!(matches!(err, CandidateCallError::TicketMismatch), "{err:?}");
    }
    assert!(fake.transcribe_requests().is_empty());
    assert_no_budget_change(&store, w.org).await;
}

#[tokio::test]
async fn a_withdrawn_consent_sends_nothing() {
    let w = World::new().await;
    let ticket = w.ticket(Purpose::InterviewRecording).await;
    w.consent(
        Purpose::InterviewRecording,
        ConsentAction::Withdrawn,
        start() + jiff::SignedDuration::from_secs(1),
    )
    .await;
    let (gateway, fake, store) = w.fake(GatewaySettings::default());

    for audio in w.each_subject() {
        let err = gateway
            .transcribe_for_candidate(&w.ctx(), &ticket, audio, &NoFurtherCheck)
            .await
            .unwrap_err();

        assert!(
            matches!(
                err,
                CandidateCallError::AttemptRefused { reason: RefusalReason::Consent, ref sent }
                    if sent.is_empty()
            ),
            "{err:?}"
        );
        assert!(fake.transcribe_requests().is_empty());
        let counter = store
            .budget_counter(w.org.as_uuid(), budget_window(start()).0)
            .await
            .unwrap();
        assert_eq!((counter.used, counter.reserved), (0, 0));
    }
}

#[tokio::test]
async fn a_budget_too_small_for_the_audio_refuses_before_the_call() {
    let w = World::new().await;
    let ticket = w.ticket(Purpose::InterviewRecording).await;
    let (gateway, fake, _) = w.fake(GatewaySettings {
        monthly_token_budget: 149,
        ..GatewaySettings::default()
    });

    for audio in w.each_subject() {
        let err = gateway
            .transcribe_for_candidate(&w.ctx(), &ticket, audio, &NoFurtherCheck)
            .await
            .unwrap_err();

        assert!(
            matches!(
                err,
                CandidateCallError::Llm(LlmError::BudgetExhausted { .. })
            ),
            "{err:?}"
        );
        assert!(fake.transcribe_requests().is_empty());
    }
}

#[tokio::test]
async fn a_transient_failure_is_not_retried_and_an_untagged_audio_is_an_error() {
    let w = World::new().await;
    let ticket = w.ticket(Purpose::InterviewRecording).await;
    let (gateway, fake, _) = w.fake(GatewaySettings::default());
    fake.script_transcription(TranscribeStep::Fail(LlmError::ProviderUnavailable));
    let untagged = AudioInput {
        bytes: opus_fixture(3, &[]).into(),
        ..w.audio(3)
    };

    for (audio, status) in [(w.audio(3), None), (untagged, Some(422))] {
        let err = gateway
            .transcribe_for_candidate(&w.ctx(), &ticket, audio, &NoFurtherCheck)
            .await
            .unwrap_err();
        let CandidateCallError::AfterDispatch { cause, sent } = err else {
            panic!("{err:?}");
        };
        assert_eq!(sent.len(), 1);
        match status {
            None => assert!(matches!(cause, LlmError::ProviderUnavailable)),
            Some(status) => {
                assert!(matches!(cause, LlmError::ProviderRejected { status: s } if s == status))
            }
        }
    }
    assert_eq!(fake.transcribe_requests().len(), 2, "one request per call");
}

/// A gateway with `case`'s real adapter against a mock server, authorized on the world's
/// database. No timeout fires while the mock answers.
async fn adapter(case: &Case, w: &World, replies: Vec<Fixture>) -> Harness {
    let mock = MockProvider::start(replies).await;
    let clock = Arc::new(ManualClock::new(start()).holding_every_sleep());
    let store = Arc::new(InMemoryUsageStore::new());
    let config = ProviderConfig {
        endpoint_source: EndpointSource::Operator,
        provider: case.kind,
        base_url: Some(mock.url(case.base_path)),
        model: MODEL.to_owned(),
        api_key: Secret::new(match case.key_header {
            Some(_) => TEST_KEY.to_owned(),
            None => String::new(),
        }),
        embedding_model: None,
        account_generation: None,
    };
    let http = ProviderHttp::direct(clock.clone()).expect("http client");
    let gateway = LlmGateway::new(
        GatewaySettings::default(),
        Arc::new(StaticCredentialResolver::new(config)),
        store.clone(),
        clock.clone(),
    )
    .with_provider(adapter_for(case.kind, &http))
    .with_authorization_pool(w.pool.clone());
    Harness {
        gateway,
        store,
        clock,
        mock,
    }
}

#[tokio::test]
async fn the_openai_compatible_adapter_posts_the_audio_as_multipart() {
    let w = World::new().await;
    let ticket = w.ticket(Purpose::InterviewRecording).await;
    let case = &CASES[0];
    let h = adapter(case, &w, vec![Fixture::load(case, "transcription_success")]).await;
    let audio = w.audio(3);

    let heard = h
        .gateway
        .transcribe_for_candidate(&w.ctx(), &ticket, audio.clone(), &NoFurtherCheck)
        .await
        .unwrap();

    assert_eq!(heard.value.text, "I led the migration.");
    assert_eq!(heard.value.language.as_deref(), Some("pt"));
    assert_eq!(heard.model, "whisper-1");
    assert!(!format!("{:?}", heard.value).contains("Canary"));
    assert!(!format!("{heard:?}").contains("Canary"));
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    let proof = require_active_consent(
        &mut tx,
        w.unit,
        w.candidate,
        Purpose::InterviewRecording,
        start(),
    )
    .await
    .unwrap();
    let outcome = serde_json::json!({"language": heard.value.language});
    ai_audit::append(
        &mut tx,
        &proof,
        NewAiAuditEntry {
            completion: &heard,
            feature: "screening.transcription",
            prompt_version: "1",
            weights: &Weights::default(),
            outcome: &outcome,
        },
        start(),
    )
    .await
    .unwrap();
    assert!(ai_audit::verify(&mut tx).await.unwrap().verified);
    tx.commit().await.unwrap();
    let mut tx = w.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(w.org.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let canaries: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ai_scoring_audit_logs a
        JOIN ai_audit_payloads p ON p.organization_id = a.organization_id AND p.entry_id = a.id
        WHERE a.organization_id = $1 AND (to_jsonb(a)::text || to_jsonb(p)::text) LIKE '%Canary%'",
    )
    .bind(w.org.as_uuid())
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(canaries, 0);
    tx.commit().await.unwrap();
    let requests = h.mock.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.target, "/v1/audio/transcriptions");
    assert_eq!(
        request.header("authorization"),
        case.key_header.map(|(_, value)| value)
    );
    let boundary = request
        .header("content-type")
        .and_then(|value| value.strip_prefix("multipart/form-data; boundary="))
        .expect("multipart")
        .to_owned();
    let at = request
        .body
        .windows(audio.bytes.len())
        .position(|window| window == &*audio.bytes)
        .expect("the audio bytes are sent as they are");
    let mut around = request.body.clone();
    around.splice(at..at + audio.bytes.len(), *b"AUDIO");
    let around = String::from_utf8(around)
        .unwrap()
        .replace(&boundary, "BOUNDARY");
    let part = |name: &str, value: &str| {
        format!("--BOUNDARY\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n")
    };
    assert_eq!(
        around,
        format!(
            "{}{}{}--BOUNDARY\r\nContent-Disposition: form-data; name=\"file\"; \
             filename=\"audio.ogg\"\r\nContent-Type: audio/ogg\r\n\r\nAUDIO\r\n--BOUNDARY--\r\n",
            part("model", "whisper-1"),
            part("response_format", "json"),
            part("language", "pt"),
        )
    );
    assert_eq!(h.store.records()[0].outcome, UsageOutcome::Success);
    assert_eq!(h.store.records()[0].input_tokens, 150, "no usage reported");
}

#[tokio::test]
async fn the_other_adapters_are_unsupported_before_any_io() {
    let w = World::new().await;
    let ticket = w.ticket(Purpose::InterviewRecording).await;
    for case in &CASES[1..] {
        let h = adapter(case, &w, Vec::new()).await;
        let err = h
            .gateway
            .transcribe_for_candidate(&w.ctx(), &ticket, w.audio(3), &NoFurtherCheck)
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                CandidateCallError::Llm(LlmError::Unsupported {
                    capability: "transcription"
                })
            ),
            "{}: {err:?}",
            case.dir
        );
        assert!(h.mock.requests().is_empty(), "{}", case.dir);
        assert_no_budget_change(&h.store, w.org).await;
    }
}

#[tokio::test]
async fn a_rate_limit_refuses_before_the_call() {
    let w = World::new().await;
    let ticket = w.ticket(Purpose::InterviewRecording).await;
    for audio in w.each_subject() {
        let (gateway, fake, _) = w.fake(GatewaySettings {
            rate_per_minute: 1,
            ..GatewaySettings::default()
        });
        gateway
            .transcribe_for_candidate(&w.ctx(), &ticket, audio.clone(), &NoFurtherCheck)
            .await
            .unwrap();

        let err = gateway
            .transcribe_for_candidate(&w.ctx(), &ticket, audio, &NoFurtherCheck)
            .await
            .unwrap_err();

        assert!(
            matches!(err, CandidateCallError::Llm(LlmError::RateLimited { .. })),
            "{err:?}"
        );
        assert_eq!(fake.transcribe_requests().len(), 1);
    }
}

/// A gateway with the fake a served instance runs, which records nothing.
fn served(w: &World) -> LlmGateway {
    let (gateway, _, _) = w.fake(GatewaySettings::default());
    gateway.with_provider(Arc::new(FakeProvider::non_recording()))
}

async fn heard(
    gateway: &LlmGateway,
    w: &World,
    ticket: &ConsentTicket,
    audio: AudioInput,
) -> Result<String, CandidateCallError> {
    gateway
        .transcribe_for_candidate(&w.ctx(), ticket, audio, &NoFurtherCheck)
        .await
        .map(|completion| completion.value.text)
}

fn assert_unreadable(result: Result<String, CandidateCallError>) {
    assert!(
        matches!(
            result,
            Err(CandidateCallError::AfterDispatch {
                cause: LlmError::ProviderRejected { status: 422 },
                ..
            })
        ),
        "{result:?}"
    );
}

#[tokio::test]
async fn the_fake_answers_an_interview_turn_by_its_attempt_and_number() {
    let w = World::new().await;
    let ticket = w.ticket(Purpose::InterviewRecording).await;
    let gateway = served(&w);
    let turn = |attempt, answer| {
        heard(
            &gateway,
            &w,
            &ticket,
            w.clip(JOURNEY_TITLE, attempt, answer),
        )
    };

    let first = turn(1, 1).await.unwrap();
    let second = turn(1, 2).await.unwrap();
    let again = turn(2, 1).await.unwrap();

    assert!(
        first.starts_with("At Northwind, our nightly billing export"),
        "{first}"
    );
    assert!(
        second.starts_with("The result was that the export"),
        "{second}"
    );
    assert!(
        again.starts_with("In my second year at Northwind"),
        "{again}"
    );
    assert_eq!(turn(1, 1).await.unwrap(), first, "a retry");
    let (left, right) = tokio::join!(turn(1, 2), turn(1, 2));
    assert_eq!(left.unwrap(), second);
    assert_eq!(right.unwrap(), second);
    // Five planned questions with one follow-up each, in both official attempts.
    let mut lines = std::collections::HashSet::new();
    for attempt in 1..=2 {
        for answer in 1..=10 {
            assert!(lines.insert(turn(attempt, answer).await.unwrap()));
        }
    }
}

#[tokio::test]
async fn a_turn_the_script_does_not_hold_is_refused() {
    let w = World::new().await;
    let ticket = w.ticket(Purpose::InterviewRecording).await;
    let gateway = served(&w);

    for (title, attempt, answer) in [
        ("Backend Engineer", 1, 1),
        ("Backend Engineer [[interview-script:unknown]]", 1, 1),
        (
            "Backend Engineer [[interview-script:interview-room-journey",
            1,
            1,
        ),
        (JOURNEY_TITLE, 0, 1),
        (JOURNEY_TITLE, 1, 0),
        (JOURNEY_TITLE, 3, 1),
        (JOURNEY_TITLE, 1, 11),
        (JOURNEY_TITLE, u16::MAX, u16::MAX),
    ] {
        let clip = w.clip(title, attempt, answer);
        assert_unreadable(heard(&gateway, &w, &ticket, clip).await);
    }
}

#[tokio::test]
async fn a_queued_step_comes_before_the_script_and_a_marker_never_changes_a_screening_message() {
    let w = World::new().await;
    let ticket = w.ticket(Purpose::InterviewRecording).await;
    let (gateway, fake, _) = w.fake(GatewaySettings::default());
    fake.script_transcription(TranscribeStep::Fail(LlmError::ProviderUnavailable));

    let failed = heard(&gateway, &w, &ticket, w.clip(JOURNEY_TITLE, 1, 1)).await;
    assert!(
        matches!(
            failed,
            Err(CandidateCallError::AfterDispatch {
                cause: LlmError::ProviderUnavailable,
                ..
            })
        ),
        "{failed:?}"
    );

    let message = AudioInput {
        bytes: opus_fixture(3, &[(FAKE_TRANSCRIPT_COMMENT, JOURNEY_TITLE)]).into(),
        ..w.audio(3)
    };
    assert_eq!(
        heard(&gateway, &w, &ticket, message).await.unwrap(),
        JOURNEY_TITLE
    );
}

#[test]
fn the_multipart_body_of_a_webm_clip_does_not_depend_on_its_subject() {
    let request = |subject| ProviderTranscribeRequest {
        purpose: "interviews.transcription",
        model: "whisper-1".to_owned(),
        audio: AudioInput {
            organization_id: OrganizationId::new(),
            candidate_id: CandidateId::new(),
            bytes: WEBM.into(),
            media_type: AudioMediaType::Webm,
            seconds: 3,
            language_hint: None,
            subject,
        },
    };
    let turn = request(AudioSubject::InterviewTurn {
        job_title: TITLE_CANARY.to_owned(),
        attempt: 2,
        answer: 7,
    });

    let body = transcription_body(&turn, "BOUNDARY");

    assert_eq!(
        body,
        transcription_body(&request(AudioSubject::ScreeningMessage), "BOUNDARY")
    );
    let text = String::from_utf8_lossy(&body);
    assert!(
        text.contains("filename=\"audio.webm\"\r\nContent-Type: audio/webm\r\n"),
        "{text}"
    );
    assert!(!text.contains("ZQXTITLECANARY"));
    let debug = format!("{turn:?}");
    assert!(
        debug.contains("InterviewTurn") && debug.contains("attempt: 2"),
        "{debug}"
    );
    assert!(
        debug.contains("answer: 7") && !debug.contains("ZQXTITLECANARY"),
        "{debug}"
    );
}

#[tokio::test]
async fn a_job_title_reaches_no_provider_error_or_audit_entry() {
    let w = World::new().await;
    let ticket = w.ticket(Purpose::InterviewRecording).await;
    let case = &CASES[0];
    let h = adapter(
        case,
        &w,
        vec![
            Fixture::load(case, "transcription_success"),
            Fixture::load(case, "transcription_success"),
        ],
    )
    .await;
    let turn = w.clip(TITLE_CANARY, 1, 1);
    let message = AudioInput {
        subject: AudioSubject::ScreeningMessage,
        ..turn.clone()
    };

    // The digest of both entries is over the audio's own digest and nothing else.
    let audio_digest = format!("sha256:{}", hex::encode(Sha256::digest(&turn.bytes)));
    for audio in [turn, message] {
        let heard = h
            .gateway
            .transcribe_for_candidate(&w.ctx(), &ticket, audio, &NoFurtherCheck)
            .await
            .unwrap();
        assert!(!format!("{heard:?}").contains("ZQXTITLECANARY"));
        let mut tx = testing::tenant_tx(&w.pool, w.org).await;
        let proof = require_active_consent(
            &mut tx,
            w.unit,
            w.candidate,
            Purpose::InterviewRecording,
            start(),
        )
        .await
        .unwrap();
        let entry = ai_audit::append(
            &mut tx,
            &proof,
            NewAiAuditEntry {
                completion: &heard,
                feature: "interviews.transcription",
                prompt_version: "1",
                weights: &Weights::default(),
                outcome: &serde_json::json!({}),
            },
            start(),
        )
        .await
        .unwrap();
        let compared = ai_audit::compare_inputs(
            &mut tx,
            entry,
            &[("untrusted_candidate_data", &audio_digest)],
        )
        .await
        .unwrap();
        assert_eq!(compared, Some(InputComparison::Matches));
        tx.commit().await.unwrap();
    }

    for request in h.mock.requests() {
        assert!(!format!("{:?}", request.headers).contains("ZQXTITLECANARY"));
        assert!(!String::from_utf8_lossy(&request.body).contains("ZQXTITLECANARY"));
    }
    let mut tx = w.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(w.org.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let (entries, canaries): (i64, i64) = sqlx::query_as(
        "SELECT count(*),
           count(*) FILTER (WHERE (to_jsonb(a)::text || to_jsonb(p)::text) LIKE '%ZQXTITLECANARY%')
         FROM ai_scoring_audit_logs a
         JOIN ai_audit_payloads p ON p.organization_id = a.organization_id AND p.entry_id = a.id
         WHERE a.organization_id = $1",
    )
    .bind(w.org.as_uuid())
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!((entries, canaries), (2, 0));
    tx.commit().await.unwrap();

    // An error of a refused turn names nothing of it either.
    let refused = heard(
        &served(&w),
        &w,
        &ticket,
        w.clip("ZQXTITLECANARY Engineer", 1, 1),
    )
    .await
    .unwrap_err();
    assert!(!format!("{refused} {refused:?}").contains("ZQXTITLECANARY"));
}
