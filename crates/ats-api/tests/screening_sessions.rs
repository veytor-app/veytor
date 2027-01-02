//! ATS-008 S1b: the session operations of async screening spec §7.5 over HTTP, with the fake
//! channel.

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_api::app::{AppState, AuthConfig, LayerConfig};
use ats_api::screening::ScreeningConfig;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::auth::{OrgRole, SessionSettings};
use ats_core::ids::{BusinessUnitId, OrganizationId};
use ats_core::messaging::ChannelKind;
use ats_core::messaging::tokens::PageTokenKey;
use ats_core::testing::{self, fake_channel::FakeChannel, pipeline::insert_application};
use axum::Router;
use base64::Engine as _;
use serde_json::{Value, json};
use uuid::Uuid;

use common::{AuthApp, ORIGIN, TestResponse, call, session_for, start_time};

struct World {
    app: AuthApp,
    router: Router,
    org: OrganizationId,
    unit: BusinessUnitId,
    admin: String,
    recruiter: String,
    interviewer: String,
    application: Uuid,
}

impl World {
    async fn new() -> Self {
        Self::with_storage(None).await
    }

    async fn with_storage(storage: Option<ats_core::storage::ConfiguredStore>) -> Self {
        let app = AuthApp::new().await;
        let pool = &app.pool;
        let (org, unit) = testing::create_organization(pool, "screening-api").await;
        let admin =
            testing::insert_user(pool, org, "admin@example.com", OrgRole::Admin, None).await;
        let mut members = Vec::new();
        for (email, role) in [
            ("recruiter@example.com", BusinessUnitRole::Recruiter),
            ("interviewer@example.com", BusinessUnitRole::Interviewer),
        ] {
            let user = testing::insert_user(pool, org, email, OrgRole::Member, None).await;
            testing::insert_membership(pool, org, user, unit, role).await;
            members.push(session_for(pool, org, user).await);
        }
        let candidate = testing::insert_candidate(
            pool,
            org,
            unit,
            admin,
            "Candidate",
            "candidate@example.com",
            start_time(),
        )
        .await;
        let application = insert_application(pool, org, unit, candidate, admin, start_time())
            .await
            .application_id;

        let mut state = AppState::new(pool.clone(), testing::digest_keys())
            .with_clock(app.clock.clone())
            .with_passwords(app.passwords.clone())
            .with_auth(AuthConfig {
                public_origin: Some(ORIGIN.to_owned()),
                sessions: SessionSettings::default(),
                trusted_proxies: Vec::new(),
            });
        state.storage = storage;
        state.email = Some(Arc::new(ats_core::email::RecordingEmailSender::default()));
        state.screening_hash_key = Some(testing::screening_hash_key());
        let key = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
        state.screening = Some(ScreeningConfig {
            upload: Default::default(),
            page_key: PageTokenKey::from_lookup(&|_| Some(key.clone()))
                .unwrap()
                .unwrap(),
            reply_days: 7,
            turn_debounce: Duration::ZERO,
            channels: vec![Arc::new(FakeChannel::new(ChannelKind::Email))],
        });
        Self {
            router: ats_api::app::router(state, LayerConfig::default()),
            admin: session_for(pool, org, admin).await,
            recruiter: members.remove(0),
            interviewer: members.remove(0),
            app,
            org,
            unit,
            application,
        }
    }

    async fn erase(&self) {
        use ats_core::ai::Clock;
        use ats_core::privacy::erasure::{Erasure, ErasureStatus, Requester};
        use ats_core::privacy::registry::CandidateRef;
        let erasure = Erasure::new(self.app.pool.clone(), testing::digest_keys())
            .with_test_profiles(|country| {
                let mut profile =
                    ats_core::country_packs::CountryPackRegistry::privacy_profile(country);
                profile.legal_hold_days = 0;
                profile
            });
        erasure.prepare().await.unwrap();
        let candidate = self.scalar("SELECT id FROM candidates").await;
        let admin = self
            .scalar("SELECT id FROM users WHERE email = 'admin@example.com'")
            .await;
        let mut tx = testing::tenant_tx(&self.app.pool, self.org).await;
        let result = erasure
            .erase(
                &mut tx,
                &CandidateRef {
                    business_unit_id: self.unit,
                    candidate_id: ats_core::ids::CandidateId::from_uuid(candidate),
                    at: self.app.clock.now(),
                },
                Requester::Staff(ats_core::ids::UserId::from_uuid(admin)),
                None,
            )
            .await
            .unwrap();
        assert_eq!(result.status, ErasureStatus::Completed);
        tx.commit().await.unwrap();
    }

    async fn questions(&self) {
        let job: Uuid = self.scalar("SELECT job_id FROM applications").await;
        let uri = format!(
            "/v1/business-units/{}/jobs/{job}/screening-questions",
            self.unit.as_uuid()
        );
        let body = json!({ "questions": [
            { "text": "Why this role?", "criteria": [{ "text": "A reason" }] }
        ]});
        let response = call(&self.router, "PUT", &uri, &self.admin, Some(body)).await;
        assert_eq!(response.status, 200, "{}", response.text);
    }

    async fn scalar<T>(&self, sql: &str) -> T
    where
        T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
    {
        let mut tx = self.app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(self.org.as_uuid().to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query_scalar(sql).fetch_one(&mut *tx).await.unwrap()
    }

    async fn admin_key(&self) -> String {
        let response = call(
            &self.router,
            "POST",
            "/v1/api-keys",
            &self.admin,
            Some(json!({ "name": "Screening", "grant": { "role": "admin" } })),
        )
        .await;
        assert_eq!(response.status, 201, "{}", response.text);
        response.json()["key"].as_str().unwrap().to_owned()
    }

    async fn with_key(
        &self,
        key: &str,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> TestResponse {
        let mut request = common::session_request(method, uri, None, body.as_ref());
        request
            .headers_mut()
            .insert("authorization", format!("Bearer {key}").parse().unwrap());
        common::send(&self.router, request).await
    }

    fn uri(&self, rest: &str) -> String {
        format!("/v1/business-units/{}/{rest}", self.unit.as_uuid())
    }

    fn application_uri(&self, rest: &str) -> String {
        self.uri(&format!("applications/{}/{rest}", self.application))
    }

    async fn start(&self, session: &str, body: Value) -> TestResponse {
        let uri = self.application_uri("screening-sessions");
        call(&self.router, "POST", &uri, session, Some(body)).await
    }

    async fn get(&self, session: &str, uri: &str) -> TestResponse {
        call(&self.router, "GET", uri, session, None).await
    }

    async fn post(&self, session: &str, uri: &str, body: Option<Value>) -> TestResponse {
        call(&self.router, "POST", uri, session, body).await
    }
}

fn problem(response: &TestResponse, status: u16, slug: &str) {
    assert_eq!(response.status, status, "{}", response.text);
    assert_eq!(
        response.json()["type"],
        format!("urn:talvoro:problem:{slug}"),
        "{}",
        response.text
    );
}

#[tokio::test]
async fn a_recruiter_starts_reads_and_cancels_a_screening() {
    let world = World::new().await;
    let recruiter = world.recruiter.as_str();

    problem(
        &world.start(recruiter, json!({})).await,
        409,
        "screening-not-configured",
    );
    world.questions().await;

    let channels = world
        .get(recruiter, &world.application_uri("screening/channels"))
        .await;
    assert_eq!(channels.status, 200, "{}", channels.text);
    let channels = channels.json();
    let email = channels["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["channel"] == "email")
        .unwrap();
    assert_eq!(email["available"], true);

    let started = world.start(recruiter, json!({ "channel": "email" })).await;
    assert_eq!(started.status, 201, "{}", started.text);
    let session = started.json();
    assert_eq!(session["status"], "initiated");
    assert_eq!(session["channel"], "email");
    assert_eq!(session["questions"][0]["text"], "Why this role?");
    assert_eq!(session["questions"][0]["score"], Value::Null);
    assert_eq!(session["timeline"].as_array().unwrap().len(), 1);
    let id = session["id"].as_str().unwrap();

    let again = world.start(recruiter, json!({})).await;
    problem(&again, 409, "screening-session-active");
    assert_eq!(again.json()["session_id"], id);

    let list = world
        .get(recruiter, &world.application_uri("screening-sessions"))
        .await;
    assert_eq!(list.json()["items"][0]["id"], id, "{}", list.text);
    let read = world
        .get(recruiter, &world.uri(&format!("screening-sessions/{id}")))
        .await;
    assert_eq!(read.status, 200, "{}", read.text);

    let message = session["timeline"][0]["id"].as_str().unwrap();
    let audio = world.uri(&format!("screening-sessions/{id}/messages/{message}/audio"));
    let missing = world.uri(&format!(
        "screening-sessions/{id}/messages/{}/audio",
        uuid::Uuid::new_v4()
    ));
    let absent = world.get(recruiter, &audio).await;
    assert_eq!(absent.status, 404);
    assert_eq!(world.get(recruiter, &missing).await.status, 404);
    let cancel = world.uri(&format!("screening-sessions/{id}/cancel"));
    let cancelled = world.post(recruiter, &cancel, None).await;
    assert_eq!(cancelled.status, 200, "{}", cancelled.text);
    assert_eq!(cancelled.json()["end_reason"], "cancelled");
    problem(&world.post(recruiter, &cancel, None).await, 409, "conflict");
}

#[tokio::test]
async fn an_interviewer_and_a_recruiter_are_refused_what_they_may_not_do() {
    let world = World::new().await;
    world.questions().await;
    let started = world.start(&world.admin, json!({})).await;
    assert_eq!(started.status, 201, "{}", started.text);
    let id = started.json()["id"].as_str().unwrap().to_owned();
    let session = world.uri(&format!("screening-sessions/{id}"));

    let interviewer = world.interviewer.as_str();
    for response in [
        world
            .get(interviewer, &world.application_uri("screening/channels"))
            .await,
        world.start(interviewer, json!({})).await,
        world
            .get(interviewer, &world.application_uri("screening-sessions"))
            .await,
        world.get(interviewer, &session).await,
        world
            .post(interviewer, &format!("{session}/cancel"), None)
            .await,
    ] {
        problem(&response, 403, "forbidden");
    }

    let confirm = format!("{session}/confirm-recipient");
    let confirmation = Some(json!({ "confirmation": true }));
    problem(
        &world
            .post(&world.recruiter, &confirm, confirmation.clone())
            .await,
        403,
        "forbidden",
    );
    problem(
        &world.post(&world.admin, &confirm, Some(json!({}))).await,
        422,
        "validation-failed",
    );
    problem(
        &world.post(&world.admin, &confirm, confirmation).await,
        409,
        "conflict",
    );
}

#[tokio::test]
async fn a_process_without_an_adapter_offers_no_channel() {
    let world = World::new().await;
    world.questions().await;
    let response = world.start(&world.admin, json!({ "channel": "sms" })).await;
    problem(&response, 409, "messaging-channel-unavailable");
    assert_eq!(
        response.json()["channels"],
        json!([{ "channel": "sms", "available": false, "reason": "not_configured" }])
    );
}

#[tokio::test]
async fn an_api_key_starts_and_cancels_a_screening() {
    let world = World::new().await;
    world.questions().await;
    let key = world.admin_key().await;

    let started = world
        .with_key(
            &key,
            "POST",
            &world.application_uri("screening-sessions"),
            Some(json!({})),
        )
        .await;
    assert_eq!(started.status, 201, "{}", started.text);
    let id = started.json()["id"].as_str().unwrap().to_owned();
    let session = started.json();
    let message = session["timeline"][0]["id"].as_str().unwrap();
    let audio = world.uri(&format!("screening-sessions/{id}/messages/{message}/audio"));
    assert_eq!(world.with_key(&key, "GET", &audio, None).await.status, 404);
    let cancel = world.uri(&format!("screening-sessions/{id}/cancel"));
    let cancelled = world.with_key(&key, "POST", &cancel, None).await;
    assert_eq!(cancelled.status, 200, "{}", cancelled.text);
}

async fn playable_answer(root: &std::path::Path) -> (World, Uuid, String, Vec<u8>) {
    use ats_core::storage::{ConfiguredStore, DEFAULT_MAX_OBJECT_BYTES, LocalFsObjectStore};

    let store = Arc::new(LocalFsObjectStore::new(
        root.to_owned(),
        vec![1; 32].into(),
        DEFAULT_MAX_OBJECT_BYTES,
        Arc::new(ats_core::ai::SystemClock),
    ));
    let world = World::with_storage(Some(ConfiguredStore::Local(store.clone()))).await;
    let (session, uri, bytes) = insert_audio_answer(&world, Some(store.as_ref())).await;
    (world, session, uri, bytes)
}

async fn insert_audio_answer(
    world: &World,
    store: Option<&dyn ats_core::storage::ObjectStore>,
) -> (Uuid, String, Vec<u8>) {
    world.questions().await;
    let started = world
        .start(&world.recruiter, json!({"channel":"email"}))
        .await;
    assert_eq!(started.status, 201);
    let session = Uuid::parse_str(started.json()["id"].as_str().unwrap()).unwrap();
    let (message, bytes) =
        common::insert_audio_answer(&world.app.pool, world.org, session, store).await;
    let uri = world.uri(&format!(
        "screening-sessions/{session}/messages/{message}/audio"
    ));
    (session, uri, bytes)
}

async fn record_scores(
    world: &World,
    session: Uuid,
    candidate: ats_core::ids::CandidateId,
    message: Uuid,
    results: &Value,
) -> (
    ats_core::tenancy::TenantTx,
    ats_core::repo::screening_answer_scores::AnswerScore,
    Uuid,
) {
    use ats_core::ai::{AiCallContext, CandidateRequest, Clock, FakeProvider, NoFurtherCheck};
    use ats_core::country_packs::Purpose;
    use ats_core::privacy::ai_audit::{self, NewAiAuditEntry, Weights};
    use ats_core::privacy::consents::ConsentAction;
    use ats_core::privacy::guard::require_active_consent;
    use ats_core::repo::screening_answer_scores::AnswerScore;
    let pool = &world.app.pool;
    let now = world.app.clock.now();
    let purpose = Purpose::AiScoring;
    testing::ai_feature::append_consent(
        pool,
        world.org,
        world.unit,
        candidate,
        purpose,
        ConsentAction::Granted,
        1,
        None,
        now,
    )
    .await;
    let mut tx = testing::tenant_tx(pool, world.org).await;
    let proof = require_active_consent(&mut tx, world.unit, candidate, purpose, now)
        .await
        .unwrap();
    let input = ats_core::privacy::ai_inputs::profile(&mut tx, &proof)
        .await
        .unwrap();
    let ticket = proof.ticket();
    tx.commit().await.unwrap();
    let fake = Arc::new(FakeProvider::new());
    fake.respond_for("screening.score", json!({"score":100,"citations":[]}));
    let gateway = testing::ai_feature::fake_gateway(fake, world.app.clock.clone())
        .with_authorization_pool(pool.clone());
    let mut evaluations = Vec::new();
    for attempt in 0..2 {
        let completion = gateway
            .complete_for_candidate::<Value>(
                &AiCallContext {
                    organization_id: world.org.as_uuid(),
                    purpose: "screening.score",
                    request_id: format!("{session}-{attempt}"),
                },
                &ticket,
                CandidateRequest {
                    instructions: "Assess the answer.".into(),
                    inputs: vec![input.clone()],
                    image: None,
                    schema: testing::ai_feature::schema(),
                    max_output_tokens: 300,
                },
                &NoFurtherCheck,
            )
            .await
            .unwrap();
        evaluations.push(completion);
    }
    let mut tx = testing::tenant_tx(pool, world.org).await;
    let proof = require_active_consent(&mut tx, world.unit, candidate, purpose, now)
        .await
        .unwrap();
    let first = ai_audit::append(
        &mut tx,
        &proof,
        NewAiAuditEntry {
            completion: &evaluations[0],
            feature: "screening.score",
            prompt_version: "1",
            weights: &Weights::default(),
            outcome: &json!({"session_id":session,"message_ids":[message],"part_lengths":[6],
                "score":0,"vague":true,"criteria_results":[]}),
        },
        now,
    )
    .await
    .unwrap();
    let audit = ai_audit::append(
        &mut tx,
        &proof,
        NewAiAuditEntry {
            completion: &evaluations[1],
            feature: "screening.score",
            prompt_version: "1",
            weights: &Weights::default(),
            outcome: &json!({
                "session_id": session, "message_ids": [message], "score": 100,
                "vague": false, "part_lengths":[6], "criteria_results": results
            }),
        },
        now,
    )
    .await
    .unwrap();
    let score = AnswerScore {
        status: "scored".into(),
        reason: None,
        score: Some(100),
        vague: Some(true),
        criteria_results: Some(results.clone()),
        ai_audit_log_id: Some(audit.as_uuid()),
        scored_at: now,
    };
    (tx, score, first.as_uuid())
}

#[tokio::test]
async fn erasure_keeps_the_score_without_evidence_and_hides_both_staff_reads() {
    use ats_core::ai::{AiCallContext, CandidateRequest, Clock, FakeProvider, NoFurtherCheck};
    use ats_core::country_packs::Purpose;
    use ats_core::ids::CandidateId;
    use ats_core::privacy::ai_audit::{self, NewAiAuditEntry, Weights};
    use ats_core::privacy::consents::ConsentAction;
    use ats_core::privacy::guard::require_active_consent;
    use ats_core::repo::screening_answer_scores::{AnswerScore, store};

    let world = World::new().await;
    let (session, audio, _) = insert_audio_answer(&world, None).await;
    let candidate = CandidateId::from_uuid(
        world
            .scalar("SELECT candidate_id FROM messaging_sessions")
            .await,
    );
    let question = world
        .scalar("SELECT (questions_snapshot->0->>'id')::uuid FROM messaging_sessions")
        .await;
    let criterion: Uuid = world
        .scalar(
            "SELECT (questions_snapshot->0->'criteria'->0->>'id')::uuid FROM messaging_sessions",
        )
        .await;
    let message: Uuid = world
        .scalar("SELECT id FROM messaging_messages WHERE content_kind = 'audio'")
        .await;
    let results = json!([{"criterion_id":criterion,"met":true,"unverified":false,
        "evidence":[{"message_id":message,"start":0,"end":6}]}]);
    let pool = &world.app.pool;
    let now = world.app.clock.now();
    let purpose = Purpose::AiScoring;
    testing::ai_feature::append_consent(
        pool,
        world.org,
        world.unit,
        candidate,
        purpose,
        ConsentAction::Granted,
        1,
        None,
        now,
    )
    .await;
    let mut tx = testing::tenant_tx(pool, world.org).await;
    let proof = require_active_consent(&mut tx, world.unit, candidate, purpose, now)
        .await
        .unwrap();
    let input = ats_core::privacy::ai_inputs::profile(&mut tx, &proof)
        .await
        .unwrap();
    let ticket = proof.ticket();
    tx.commit().await.unwrap();
    let fake = Arc::new(FakeProvider::new());
    fake.respond_for("screening.score", json!({"score":100,"citations":[]}));
    let gateway = testing::ai_feature::fake_gateway(fake, world.app.clock.clone())
        .with_authorization_pool(pool.clone());
    let completion = gateway
        .complete_for_candidate::<Value>(
            &AiCallContext {
                organization_id: world.org.as_uuid(),
                purpose: "screening.score",
                request_id: session.to_string(),
            },
            &ticket,
            CandidateRequest {
                instructions: "Seed an evaluation for the erasure test.".into(),
                inputs: vec![input],
                image: None,
                schema: testing::ai_feature::schema(),
                max_output_tokens: 300,
            },
            &NoFurtherCheck,
        )
        .await
        .unwrap();
    let mut tx = testing::tenant_tx(pool, world.org).await;
    let proof = require_active_consent(&mut tx, world.unit, candidate, purpose, now)
        .await
        .unwrap();
    let audit = ai_audit::append(
        &mut tx,
        &proof,
        NewAiAuditEntry {
            completion: &completion,
            feature: "screening.score",
            prompt_version: "1",
            weights: &Weights::default(),
            outcome: &json!({
                "session_id": session, "message_ids": [message], "score": 100,
                "vague": true, "criteria_results": results
            }),
        },
        now,
    )
    .await
    .unwrap();
    let score = AnswerScore {
        status: "scored".into(),
        reason: None,
        score: Some(100),
        vague: Some(true),
        criteria_results: Some(results.clone()),
        ai_audit_log_id: Some(audit.as_uuid()),
        scored_at: now,
    };
    let mut extra_criterion = results.clone();
    extra_criterion[0]["transcript"] = json!("private");
    let mut extra_evidence = results.clone();
    extra_evidence[0]["evidence"][0]["quote"] = json!("private");
    for invalid in [extra_criterion, extra_evidence] {
        let rejected = AnswerScore {
            criteria_results: Some(invalid),
            ..score.clone()
        };
        assert!(
            store(&mut tx, world.unit, candidate, session, question, &rejected)
                .await
                .is_err()
        );
    }
    assert!(
        store(&mut tx, world.unit, candidate, session, question, &score)
            .await
            .unwrap()
    );
    assert!(
        !store(&mut tx, world.unit, candidate, session, question, &score)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();

    // A row from an earlier version may carry extra fields. Never echo them to staff.
    let mut tx = testing::tenant_tx(pool, world.org).await;
    testing::try_execute(
        &mut tx,
        "UPDATE screening_answer_scores SET criteria_results = jsonb_set(
            jsonb_set(criteria_results, '{0,transcript}', '\"private\"'),
            '{0,evidence,0,quote}', '\"private\"')
         WHERE session_id = $1 AND question_id = $2",
        session,
        question,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let mut tx = testing::tenant_tx(pool, world.org).await;
    assert_eq!(
        testing::try_execute(
            &mut tx,
            "UPDATE messaging_sessions SET status = 'completed', ended_at = now(), reply_due_at = NULL
             WHERE id = $1 AND candidate_id = $2",
            session,
            candidate.as_uuid(),
        ).await.unwrap(),
        1
    );
    tx.commit().await.unwrap();

    let detail = world.uri(&format!("screening-sessions/{session}"));
    let list = world.application_uri("screening-sessions");
    let read = world.get(&world.recruiter, &detail).await;
    assert_eq!(read.status, 200);
    let before = read.json();
    assert_eq!(before["questions"][0]["score"]["criteria_results"], results);
    assert_eq!(before["questions"][0]["score"]["vague"], true);
    assert_eq!(before["overall_score"], 100);
    assert_eq!(
        world.get(&world.recruiter, &list).await.json()["items"][0]["overall_score"],
        100
    );
    assert!(
        before["timeline"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["audio"].is_object())
    );

    let original: Uuid = world.scalar("SELECT id FROM screening_answer_scores").await;
    world.erase().await;
    let retained: Value = world
        .scalar(&format!(
            "SELECT jsonb_build_object('status', status, 'score', score, 'vague', vague,
             'evidence_cleared', criteria_results IS NULL)
         FROM screening_answer_scores WHERE id = '{original}'"
        ))
        .await;
    assert_eq!(
        retained,
        json!({
            "status": score.status, "score": score.score, "vague": score.vague,
            "evidence_cleared": true,
        })
    );
    assert_eq!(
        world
            .scalar::<i64>("SELECT count(*) FROM messaging_sessions")
            .await,
        1
    );
    assert_eq!(
        world
            .scalar::<i64>(
                "SELECT count(*) FROM messaging_messages WHERE content_kind = 'audio'
        AND media_object_key IS NULL AND media_sha256 IS NULL AND media_seconds IS NULL
        AND media_bytes IS NULL AND transcript IS NULL"
            )
            .await,
        1
    );
    assert_eq!(
        world
            .scalar::<i64>("SELECT count(*) FROM ai_audit_payloads")
            .await,
        0
    );
    assert_eq!(
        world
            .scalar::<i64>("SELECT count(*) FROM ai_scoring_audit_logs")
            .await,
        1
    );
    let mut tx = testing::tenant_tx(pool, world.org).await;
    assert!(
        !store(&mut tx, world.unit, candidate, session, question, &score)
            .await
            .unwrap()
    );
    assert!(ai_audit::verify(&mut tx).await.unwrap().verified);
    tx.commit().await.unwrap();
    let read = world.get(&world.recruiter, &detail).await;
    assert_eq!(read.status, 200);
    let after = read.json();
    assert_eq!(after["id"], session.to_string());
    assert_eq!(after["status"], "completed");
    assert_eq!(after["questions"][0]["score"], Value::Null);
    assert_eq!(after["overall_score"], Value::Null);
    assert!(
        after["timeline"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["audio"].is_null() && m["transcript"].is_null())
    );
    let summary = world.get(&world.recruiter, &list).await;
    assert_eq!(summary.status, 200);
    assert_eq!(summary.json()["items"][0]["id"], session.to_string());
    assert_eq!(summary.json()["items"][0]["overall_score"], Value::Null);
    assert_eq!(world.get(&world.recruiter, &audio).await.status, 404);
}

#[tokio::test]
async fn stalled_audio_reads_reserve_capacity_until_the_request_is_cancelled() {
    use ats_core::storage::{ConfiguredStore, DEFAULT_MAX_OBJECT_BYTES, S3ObjectStore};
    use tokio::net::TcpListener;
    use tower::ServiceExt;

    // Keep the connections open without sending a response. No request reaches the test bucket.
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let mut settings = testing::s3::settings_from_env();
    settings.endpoint = format!("http://{}", listener.local_addr().unwrap());
    let store = S3ObjectStore::new(
        settings,
        DEFAULT_MAX_OBJECT_BYTES,
        Arc::new(ats_core::ai::SystemClock),
    )
    .unwrap();
    let world = World::with_storage(Some(ConfiguredStore::S3(Arc::new(store)))).await;
    let (_, uri, _) = insert_audio_answer(&world, None).await;
    let request = || common::session_request("GET", &uri, Some(&world.recruiter), None);
    let mut first = Box::pin(world.router.clone().oneshot(request()));
    let mut second = Box::pin(world.router.clone().oneshot(request()));
    let connections = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::select! {
            result = &mut first => panic!("first download finished early: {:?}", result.unwrap().status()),
            result = &mut second => panic!("second download finished early: {:?}", result.unwrap().status()),
            sockets = async { (listener.accept().await.unwrap(), listener.accept().await.unwrap()) } => sockets,
        }
    })
    .await
    .expect("both downloads reached storage");
    let busy = tokio::time::timeout(
        Duration::from_secs(10),
        common::send(&world.router, request()),
    )
    .await
    .expect("the third request returned without waiting for storage");
    problem(&busy, 503, "screening-audio-busy");
    drop(first);
    let mut replacement = Box::pin(world.router.clone().oneshot(request()));
    let reopened = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::select! {
            result = &mut replacement => panic!("replacement finished early: {:?}", result.unwrap().status()),
            socket = listener.accept() => socket.unwrap(),
        }
    })
    .await
    .expect("cancelling the first request freed its slot");
    drop((second, replacement, connections, reopened));
    let count: i64 = world
        .scalar("SELECT count(*) FROM audit_logs WHERE action = 'screening.audio_accessed'")
        .await;
    assert_eq!(count, 0);
}

#[tokio::test]
async fn stalled_audio_responses_leave_session_reads_available_and_reject_a_third_download() {
    use tower::ServiceExt;

    let root = tempfile::tempdir().unwrap();
    let (world, session, uri, _) = playable_answer(root.path()).await;
    let request = || common::session_request("GET", &uri, Some(&world.recruiter), None);
    let first = world.router.clone().oneshot(request()).await.unwrap();
    let second = world.router.clone().oneshot(request()).await.unwrap();
    assert_eq!(first.status(), 200);
    assert_eq!(second.status(), 200);

    let busy = common::send(&world.router, request()).await;
    problem(&busy, 503, "screening-audio-busy");
    let session_uri = world.uri(&format!("screening-sessions/{session}"));
    assert_eq!(world.get(&world.recruiter, &session_uri).await.status, 200);
    let count: i64 = world
        .scalar("SELECT count(*) FROM audit_logs WHERE action = 'screening.audio_accessed'")
        .await;
    assert_eq!(count, 2);

    drop(first);
    let replacement = world.router.clone().oneshot(request()).await.unwrap();
    assert_eq!(replacement.status(), 200);
    drop((second, replacement));
}

async fn record_transcription(world: &World, session: Uuid, candidate: ats_core::ids::CandidateId) {
    use ats_core::ai::{
        AiCallContext, AudioInput, AudioMediaType, AudioSubject, Clock, FakeProvider,
        NoFurtherCheck,
    };
    use ats_core::country_packs::Purpose;
    use ats_core::privacy::ai_audit::{self, NewAiAuditEntry, Weights};
    use ats_core::privacy::consents::ConsentAction;
    use ats_core::privacy::guard::require_active_consent;
    use ats_core::testing::ai_feature::{append_consent, fake_gateway};

    let pool = &world.app.pool;
    let now = world.app.clock.now();
    let purpose = Purpose::InterviewRecording;
    append_consent(
        pool,
        world.org,
        world.unit,
        candidate,
        purpose,
        ConsentAction::Granted,
        1,
        None,
        now,
    )
    .await;
    let mut tx = testing::tenant_tx(pool, world.org).await;
    let ticket = require_active_consent(&mut tx, world.unit, candidate, purpose, now)
        .await
        .unwrap()
        .ticket();
    tx.commit().await.unwrap();
    let gateway = fake_gateway(Arc::new(FakeProvider::new()), world.app.clock.clone())
        .with_authorization_pool(pool.clone());
    let completion = gateway
        .transcribe_for_candidate(
            &AiCallContext {
                organization_id: world.org.as_uuid(),
                purpose: "screening.transcription",
                request_id: session.to_string(),
            },
            &ticket,
            AudioInput {
                organization_id: world.org,
                candidate_id: candidate,
                bytes: ats_core::ai::ogg::opus_fixture(
                    3,
                    &[(ats_core::ai::fake::FAKE_TRANSCRIPT_COMMENT, "Answer")],
                )
                .into(),
                media_type: AudioMediaType::Ogg,
                seconds: 3,
                language_hint: Some("en-US".to_owned()),
                subject: AudioSubject::ScreeningMessage,
            },
            &NoFurtherCheck,
        )
        .await
        .unwrap();
    let mut tx = testing::tenant_tx(pool, world.org).await;
    let proof = require_active_consent(&mut tx, world.unit, candidate, purpose, now)
        .await
        .unwrap();
    ai_audit::append(
        &mut tx,
        &proof,
        NewAiAuditEntry {
            completion: &completion,
            feature: "screening.transcription",
            prompt_version: "1",
            weights: &Weights::default(),
            outcome: &json!({"session_id":session, "characters":6, "seconds":3}),
        },
        now,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn transcription_visibility_follows_recipient_confirmation_on_every_candidate_read() {
    use ats_core::ai::Clock;
    use common::portal::{insert_portal_session, portal_call};

    let world = World::new().await;
    let (session, _, _) = insert_audio_answer(&world, None).await;
    let candidate =
        ats_core::ids::CandidateId::from_uuid(world.scalar("SELECT id FROM candidates").await);
    record_transcription(&world, session, candidate).await;
    let message: Uuid = world
        .scalar("SELECT id FROM messaging_messages WHERE content_kind = 'audio'")
        .await;
    let question: Uuid = world
        .scalar("SELECT (questions_snapshot->0->>'id')::uuid FROM messaging_sessions")
        .await;
    let criterion: Uuid = world
        .scalar(
            "SELECT (questions_snapshot->0->'criteria'->0->>'id')::uuid FROM messaging_sessions",
        )
        .await;
    let results = json!([{"criterion_id":criterion,"met":true,"unverified":false,
        "evidence":[{"message_id":message,"start":0,"end":6}]}]);
    let mut tx = testing::tenant_tx(&world.app.pool, world.org).await;
    testing::try_execute(&mut tx, "UPDATE messaging_messages SET transcript = 'Answer', transcript_status = 'done', question_id = $2 WHERE id = $1", message, question).await.unwrap();
    tx.commit().await.unwrap();
    let (mut tx, score, first) = record_scores(&world, session, candidate, message, &results).await;
    assert!(
        ats_core::repo::screening_answer_scores::store(
            &mut tx, world.unit, candidate, session, question, &score
        )
        .await
        .unwrap()
    );
    tx.commit().await.unwrap();
    let second = score.ai_audit_log_id.unwrap();
    let path = world.uri(&format!("candidates/{candidate}"));
    let mut original = None;
    for (email, hidden) in [
        (None, false),
        (Some("corrected@example.com"), true),
        (Some("candidate@example.com"), true),
        (None, false),
    ] {
        if let Some(email) = email {
            let changed = call(
                &world.router,
                "PATCH",
                &path,
                &world.admin,
                Some(json!({"email":email})),
            )
            .await;
            assert_eq!(changed.status, 200, "{}", changed.text);
        } else if original.is_some() {
            let confirm = world.uri(&format!("screening-sessions/{session}/confirm-recipient"));
            let response = world
                .post(&world.admin, &confirm, Some(json!({"confirmation":true})))
                .await;
            assert_eq!(response.status, 200, "{}", response.text);
        }
        let (_, token) = insert_portal_session(
            &world.app.pool,
            world.org,
            world.unit,
            candidate,
            "session@example.test",
            world.app.clock.now(),
        )
        .await;
        let get = |uri| portal_call(&world.router, "GET", uri, token.cookie_value(), None);
        let overview = get("/v1/portal/me").await;
        let page = get("/v1/portal/ai-evaluations?limit=10").await;
        let portal = get("/v1/portal/export").await;
        let staff = world
            .post(&world.admin, &format!("{path}/export"), None)
            .await;
        for response in [&overview, &page, &portal, &staff] {
            assert_eq!(response.status, 200, "{}", response.text);
        }
        let rows = [
            overview.json()["ai_evaluations"].clone(),
            page.json()["items"].clone(),
            portal.json()["ai_evaluations"].clone(),
            staff.json()["ai_evaluations"].clone(),
        ];
        let visible = original.get_or_insert_with(|| rows.clone());
        for (index, (list, baseline)) in rows.iter().zip(visible.iter()).enumerate() {
            let list = list.as_array().unwrap();
            assert_eq!(list.len(), 3);
            for entry in list {
                let prior = baseline
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["id"] == entry["id"])
                    .unwrap();
                if hidden {
                    assert_eq!(
                        entry,
                        &json!({"id":prior["id"],"feature":prior["feature"],
                        "occurred_at":prior["occurred_at"],"recipient_unverified":true})
                    );
                } else {
                    assert_eq!(entry, prior);
                    if index < 2 {
                        assert!(entry.get("outcome").is_none());
                        assert_eq!(entry["provider"], prior["provider"]);
                        assert!(entry["model"].is_string());
                    } else if entry["feature"] == "screening.transcription" {
                        assert_eq!(entry["outcome"]["characters"], 6);
                    } else {
                        assert_eq!(entry["feature"], "screening.score");
                        assert_eq!(entry["outcome"]["message_ids"], json!([message]));
                        assert_eq!(entry["outcome"]["vague"], entry["id"] == first.to_string());
                    }
                }
            }
            for id in [first, second] {
                assert!(list.iter().any(|row| row["id"] == id.to_string()));
            }
        }
        for doc in [portal.json(), staff.json()] {
            let session = &doc["screenings"][0];
            if hidden {
                assert!(session["questions"].is_null());
                assert!(session["messages"].is_null());
            } else {
                let score = &session["questions"][0]["score"];
                assert!(
                    session["messages"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|row| row["id"] == message.to_string())
                );
                assert_eq!(score["vague"], true);
                assert_eq!(
                    score["criteria_results"][0]["evidence"][0]["quote"],
                    "Answer"
                );
            }
        }
        let report = world
            .post(&world.admin, "/v1/ai-audit-logs/verify", None)
            .await;
        assert_eq!(report.status, 200, "{}", report.text);
        assert_eq!(report.json()["verified"], true);
    }
}

#[tokio::test]
async fn staff_play_verified_audio_and_lose_access_after_a_contact_correction() {
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let root = tempfile::tempdir().unwrap();
    let (world, session, uri, bytes) = playable_answer(root.path()).await;
    let request = || common::session_request("GET", &uri, Some(&world.recruiter), None);
    let response = world.router.clone().oneshot(request()).await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-type"], "audio/ogg");
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.headers()["referrer-policy"], "no-referrer");
    assert_eq!(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        bytes.as_slice()
    );
    let mut tx = world.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(world.org.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE messaging_sessions SET recipient_unverified_at = now()
        WHERE organization_id = $1 AND id = $2",
    )
    .bind(world.org.as_uuid())
    .bind(session)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        world
            .router
            .clone()
            .oneshot(request())
            .await
            .unwrap()
            .status(),
        404
    );
    let count: i64 = world
        .scalar("SELECT count(*) FROM audit_logs WHERE action = 'screening.audio_accessed'")
        .await;
    assert_eq!(count, 1);
}

#[tokio::test]
async fn staff_play_verified_audio_from_s3() {
    use ats_core::storage::{ConfiguredStore, DEFAULT_MAX_OBJECT_BYTES, S3ObjectStore};
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    let prefix = testing::s3::S3TestPrefix::new();
    let store = Arc::new(
        S3ObjectStore::new(
            prefix.settings(),
            DEFAULT_MAX_OBJECT_BYTES,
            Arc::new(ats_core::ai::SystemClock),
        )
        .unwrap(),
    );
    let world = World::with_storage(Some(ConfiguredStore::S3(store.clone()))).await;
    let (_, uri, bytes) = insert_audio_answer(&world, Some(store.as_ref())).await;
    let response = world
        .router
        .clone()
        .oneshot(common::session_request(
            "GET",
            &uri,
            Some(&world.recruiter),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        bytes.as_slice()
    );
    let key: String = world
        .scalar("SELECT media_object_key FROM messaging_messages WHERE content_kind = 'audio'")
        .await;
    let key = ats_core::storage::ObjectKey::parse_stored(&key).unwrap();
    ats_core::storage::ObjectStore::delete_permanently(store.as_ref(), &key)
        .await
        .unwrap();
}

#[tokio::test]
async fn playback_rechecks_access_after_the_storage_read() {
    use ats_core::storage::{ConfiguredStore, DEFAULT_MAX_OBJECT_BYTES, S3ObjectStore};
    use sha2::{Digest, Sha256};
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;
    let mut expected = None;
    for change in [
        "correct",
        "erase",
        "UPDATE business_unit_memberships SET role = 'interviewer' WHERE role = 'recruiter'",
    ] {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let mut settings = testing::s3::settings_from_env();
        settings.endpoint = format!("http://{}", listener.local_addr().unwrap());
        let store = S3ObjectStore::new(
            settings,
            DEFAULT_MAX_OBJECT_BYTES,
            Arc::new(ats_core::ai::SystemClock),
        )
        .unwrap();
        let world = World::with_storage(Some(ConfiguredStore::S3(Arc::new(store)))).await;
        let (_, uri, bytes) = insert_audio_answer(&world, None).await;
        let request = common::session_request("GET", &uri, Some(&world.recruiter), None);
        let read = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            if change == "correct" {
                let candidate: Uuid = world.scalar("SELECT id FROM candidates").await;
                let response = call(
                    &world.router,
                    "PATCH",
                    &world.uri(&format!("candidates/{candidate}")),
                    &world.admin,
                    Some(json!({"email":"corrected@example.com"})),
                )
                .await;
                assert_eq!(response.status, 200, "{}", response.text);
            } else if change == "erase" {
                world.erase().await;
            } else {
                let mut tx = world.app.pool.begin().await.unwrap();
                sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
                    .bind(world.org.as_uuid().to_string())
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                sqlx::query(change).execute(&mut *tx).await.unwrap();
                tx.commit().await.unwrap();
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: audio/ogg\r\nContent-Length: {}\r\nx-amz-meta-sha256: {:x}\r\nConnection: close\r\n\r\n",
                bytes.len(),
                Sha256::digest(&bytes)
            );
            socket.write_all(head.as_bytes()).await.unwrap();
            socket.write_all(&bytes).await.unwrap();
        };
        let (response, ()) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(common::send(&world.router, request), read)
        })
        .await
        .unwrap();
        assert_eq!(response.status, 404);
        assert!(!response.text.contains("OggS"));
        let mut body = response.json();
        assert_eq!(body["instance"], "/v1/screening-audio");
        body.as_object_mut().unwrap().remove("trace_id");
        assert_eq!(expected.get_or_insert_with(|| body.clone()), &body);
        let count: i64 = world
            .scalar("SELECT count(*) FROM audit_logs WHERE action = 'screening.audio_accessed'")
            .await;
        assert_eq!(count, 0);
    }
}
