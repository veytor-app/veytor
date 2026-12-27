//! ATS-008 S2: the real WhatsApp adapter, the real webhook routes, and the channel inspector
//! (async screening spec §7.6, §7.7; §9 S2 criteria 2 to 6).

mod common;
#[path = "../../ats-core/tests/screening_support/mod.rs"]
mod screening_support;

use std::pin::{Pin, pin};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ats_api::app::{AppState, AuthConfig, LayerConfig};
use ats_api::screening::ScreeningConfig;
use ats_channel_inspector::{
    Inbound, Inspector, OPENING, RESUME, Receipt, Webhook, WhatsappAccount, documented_templates,
    sign,
};
use ats_core::ai::{BoxFuture, Clock as _, ManualClock};
use ats_core::auth::{OrgRole, SessionSettings};
use ats_core::ids::{CandidateId, ChannelAccountId};
use ats_core::messaging::accounts::AccountValidators;
use ats_core::messaging::adapters::whatsapp_cloud::{GraphSettings, WhatsappCloud};
use ats_core::messaging::adapters::whatsapp_webhook;
use ats_core::messaging::delivery::{self, Outcome};
use ats_core::messaging::inbound::Services;
use ats_core::messaging::ingress::{self, Ingest, WebhookAccount};
use ats_core::messaging::{
    AudioMedia, Capabilities, ChannelAccount, ChannelKind, MediaError, MediaRef, MessagingChannel,
    OutboundBody, OutboundMessage, SendResult,
};
use ats_core::messaging::{SendFailure, WindowDecision, window};
use ats_core::queue::MessageDeliveryInput;
use ats_core::secret::Secret;
use ats_core::testing;
use ats_workers::screening::{DELIVER_JOB, ScreeningQueues, ScreeningSettings};
use ats_workers::{WorkerSettings, Workers};
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine as _;
use http_body_util::BodyExt as _;
use proptest::prelude::*;
use serde_json::{Value, json};
use sqlx::postgres::PgListener;
use tokio::sync::Notify;
use tower::ServiceExt as _;
use uuid::Uuid;

use common::{ORIGIN, call, session_for, start_time};
use screening_support::{Fixture, PHONE, RecordingQueue, RecordingTurns, secret_keys};

const SECRET: &str = "provider-secret";
const VERIFY_TOKEN: &str = "verify-me";

/// The inspector's account that matches the fixture's stored one.
fn provider() -> WhatsappAccount {
    let mut account = WhatsappAccount::new("100", "200", SECRET, SECRET);
    for template in &mut account.templates {
        let renamed = if template["name"] == OPENING {
            "opening"
        } else {
            "resume"
        };
        template["name"] = json!(renamed);
    }
    account
}

struct World {
    fixture: Fixture,
    inspector: Inspector,
    adapter: Arc<WhatsappCloud>,
    router: Router,
    clock: Arc<ManualClock>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for World {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl World {
    /// The API on a loopback port with the adapter pointed at the inspector.
    async fn new(accounts: Vec<WhatsappAccount>) -> Self {
        let fixture = Fixture::new().await;
        let inspector = Inspector::start(accounts).await.unwrap();
        let graph = inspector.graph_url();
        let settings = GraphSettings::from_lookup(&|name| {
            (name == "WHATSAPP_GRAPH_BASE_URL").then(|| graph.clone())
        })
        .unwrap();
        let adapter = Arc::new(WhatsappCloud::direct(settings, None).unwrap());
        let clock = Arc::new(ManualClock::new(start_time()));
        let mut state = AppState::new(fixture.pool.clone(), testing::digest_keys())
            .with_auth(AuthConfig {
                public_origin: Some(ORIGIN.to_owned()),
                sessions: SessionSettings::default(),
                trusted_proxies: Vec::new(),
            })
            .with_clock(clock.clone())
            .with_account_validators(
                AccountValidators::default().with(ChannelKind::Whatsapp, adapter.clone()),
            );
        state.secrets = Some(Arc::new(secret_keys()));
        state.screening_hash_key = Some(fixture.hash_key.clone());
        state.screening = Some(ScreeningConfig {
            page_key: fixture.page_key.clone(),
            reply_days: 7,
            turn_debounce: Duration::ZERO,
            channels: vec![adapter.clone()],
        });
        let router = ats_api::app::router(state, LayerConfig::default());
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        inspector.deliver_to(&format!("http://{}", listener.local_addr().unwrap()));
        let served = router.clone();
        let server = tokio::spawn(async move { axum::serve(listener, served).await.unwrap() });
        Self {
            fixture,
            inspector,
            adapter,
            router,
            clock,
            server,
        }
    }

    /// A world with the stored account, a candidate on [`PHONE`], and two questions.
    async fn screening() -> Self {
        let world = Self::new(vec![provider()]).await;
        world.fixture.whatsapp_account().await;
        let token = Secret::new(VERIFY_TOKEN.to_owned());
        let sealed = ats_core::messaging::accounts::encrypt_secret(
            Some(&world.fixture.secret_keys),
            world.fixture.org,
            "verify_token",
            &token,
        )
        .unwrap();
        world
            .fixture
            .run(&format!(
                "UPDATE messaging_channel_accounts SET verify_token = decode('{}', 'hex')",
                hex::encode(sealed)
            ))
            .await;
        world
    }

    async fn application(&self, email: &str) -> Uuid {
        let application = self.fixture.application(email).await;
        self.fixture.questions_once(application).await;
        self.fixture
            .run("UPDATE jobs SET location_country_code = 'BR'")
            .await;
        self.fixture
            .run(
                "UPDATE screening_question_sets SET questions = jsonb_build_array(
                     questions->0,
                     jsonb_set(questions->0, '{id}', to_jsonb(gen_random_uuid()::text)))
                 WHERE jsonb_array_length(questions) = 1",
            )
            .await;
        application
    }

    async fn account_id(&self) -> String {
        self.fixture
            .uuid("SELECT id FROM messaging_channel_accounts")
            .await
            .to_string()
    }

    /// Starts a session and sends its opening through the adapter, without workers.
    async fn opened(&self) -> Uuid {
        let application = self.application("a@example.test").await;
        let queue = RecordingQueue::default();
        let started = self
            .fixture
            .start(&queue, application, ChannelKind::Whatsapp, true)
            .await
            .unwrap();
        assert_eq!(
            self.deliver(started.opening, &Instant::now).await,
            Outcome::Sent
        );
        started.opening
    }

    async fn deliver(
        &self,
        message: Uuid,
        monotonic: &(dyn Fn() -> Instant + Send + Sync),
    ) -> Outcome {
        self.deliver_through(self.adapter.clone(), message, monotonic)
            .await
    }

    async fn deliver_through(
        &self,
        channel: Arc<dyn MessagingChannel>,
        message: Uuid,
        monotonic: &(dyn Fn() -> Instant + Send + Sync),
    ) -> Outcome {
        let queue = RecordingQueue::default();
        let turns = RecordingTurns::default();
        let channels = [channel];
        let settings = delivery::Settings {
            session: Services {
                hash_key: &self.fixture.hash_key,
                delivery: &queue,
                turns: &turns,
                page_key: &self.fixture.page_key,
                resumes: ats_core::testing::resumes::unread_hooks(),
            },
            channels: &channels,
            secret_keys: Some(&self.fixture.secret_keys),
            public_origin: ORIGIN,
            reply_days: 7,
            lock_timeout: Duration::from_secs(5),
            monotonic,
        };
        let input = MessageDeliveryInput {
            organization_id: self.fixture.org.as_uuid(),
            message_id: message,
        };
        delivery::deliver(&self.fixture.pool, &settings, input)
            .await
            .unwrap()
    }

    async fn message(&self, inbound: Inbound) -> Webhook {
        let inbound = Inbound {
            account_id: self.account_id().await,
            from: if inbound.from.is_empty() {
                PHONE.to_owned()
            } else {
                inbound.from.clone()
            },
            ..inbound
        };
        self.inspector.inbound_webhook(&inbound).unwrap()
    }

    /// Posts a webhook to the router, with the body and signature as given.
    async fn post(
        &self,
        account: &str,
        body: &[u8],
        signature: Option<&str>,
    ) -> (StatusCode, String) {
        let mut request = Request::post(format!("/v1/webhooks/messaging/whatsapp_cloud/{account}"));
        if let Some(signature) = signature {
            request = request.header("x-hub-signature-256", signature);
        }
        let response = self
            .router
            .clone()
            .oneshot(request.body(Body::from(body.to_vec())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let mut text = String::from_utf8_lossy(&bytes).into_owned();
        // Every Problem Details body names its own request.
        if let Ok(mut problem) = serde_json::from_str::<Value>(&text) {
            problem.as_object_mut().map(|map| map.remove("trace_id"));
            text = problem.to_string();
        }
        (status, text)
    }

    async fn accept(&self, webhook: &Webhook) {
        let (status, text) = self
            .post(&webhook.account_id, &webhook.body, Some(&webhook.signature))
            .await;
        assert_eq!(status, StatusCode::OK, "{text}");
    }

    async fn text(&self, sql: &str) -> String {
        self.fixture.text(sql).await
    }

    /// The ID the provider gave the newest sent message.
    fn last_sent(&self) -> String {
        self.inspector.sent().last().unwrap().id.clone()
    }
}

fn says(text: &str) -> Inbound {
    Inbound {
        text: Some(text.to_owned()),
        ..Inbound::default()
    }
}

fn taps(button: &str, context: String) -> Inbound {
    Inbound {
        button: Some(button.to_owned()),
        context: Some(context),
        ..Inbound::default()
    }
}

/// The workers over the adapter, and a listener for their finished deliveries.
async fn workers(world: &World) -> (Workers, PgListener, ScreeningQueues) {
    let workers = Workers::start_with(
        world.fixture.pool.clone(),
        WorkerSettings {
            screening: Some(ScreeningSettings {
                hash_key: world.fixture.hash_key.clone(),
                page_key: world.fixture.page_key.clone(),
                channels: vec![world.adapter.clone()],
                secret_keys: Some(Arc::new(secret_keys())),
                public_origin: ORIGIN.to_owned(),
                reply_days: 7,
                turn_debounce: Duration::ZERO,
                lock_timeout: Duration::from_secs(5),
            }),
            ..WorkerSettings::new(world.fixture.digest_keys.clone())
        },
    )
    .await
    .unwrap();
    sqlx::raw_sql(
        "CREATE FUNCTION public.test_screening_done() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           PERFORM pg_notify('screening_done', NEW.task_queue_name);
           RETURN NEW;
         END $$;
         CREATE TRIGGER test_screening_done AFTER UPDATE OF state ON underway.task
           FOR EACH ROW WHEN (NEW.state = 'succeeded' AND OLD.state <> 'succeeded')
           EXECUTE FUNCTION public.test_screening_done();",
    )
    .execute(&world.fixture.pool)
    .await
    .unwrap();
    let mut listener = PgListener::connect_with(&world.fixture.pool).await.unwrap();
    listener.listen("screening_done").await.unwrap();
    let queues = workers.screening().unwrap().queues().clone();
    (workers, listener, queues)
}

async fn delivered(listener: &mut PgListener, mut count: usize) {
    while count > 0 {
        let notification = tokio::time::timeout(Duration::from_secs(60), listener.recv())
            .await
            .expect("a delivery succeeds")
            .unwrap();
        if notification.payload() == DELIVER_JOB {
            count -= 1;
        }
    }
}

/// Sends every message that waits.
async fn drain(world: &World) {
    let pending = "SELECT count(*) FROM messaging_messages WHERE delivery_status = 'pending'";
    while world.fixture.count(pending).await > 0 {
        let message = world
            .fixture
            .uuid(
                "SELECT id FROM messaging_messages WHERE delivery_status = 'pending'
                 ORDER BY created_at, role <> 'consent_ack' LIMIT 1",
            )
            .await;
        assert_eq!(world.deliver(message, &Instant::now).await, Outcome::Sent);
    }
}

/// Criterion 6: a whole text session, read back from the inspector.
#[tokio::test]
async fn a_text_screening_runs_through_the_inspector() {
    let world = World::screening().await;
    let application = world.application("a@example.test").await;
    let (workers, mut listener, queues) = workers(&world).await;
    world
        .fixture
        .start(&queues, application, ChannelKind::Whatsapp, true)
        .await
        .unwrap();
    delivered(&mut listener, 1).await;

    let account = world.account_id().await;
    let tap = Inbound {
        account_id: account.clone(),
        from: PHONE.to_owned(),
        ..taps("2", world.last_sent())
    };
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let post = async |inbound: &Inbound| {
        let response = client
            .post(format!(
                "{}/inspector/whatsapp/inbound",
                world.inspector.url()
            ))
            .header("content-type", "application/json")
            .body(serde_json::to_string(inbound).unwrap())
            .send()
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        assert_eq!(body["status"], 200);
    };
    post(&tap).await;
    delivered(&mut listener, 2).await;
    for (answer, sends) in [("Because.", 1), ("Also because.", 1)] {
        post(&Inbound {
            account_id: account.clone(),
            from: PHONE.to_owned(),
            ..says(answer)
        })
        .await;
        delivered(&mut listener, sends).await;
    }

    assert_eq!(
        world
            .text("SELECT status || ':' || ai_review FROM messaging_sessions")
            .await,
        "completed:declined"
    );
    let sent: Value = serde_json::from_slice(
        &client
            .get(format!("{}/inspector/messages", world.inspector.url()))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
    )
    .unwrap();
    let kinds: Vec<&str> = sent["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["payload"]["type"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["template", "text", "text", "text", "text"]);
    let opening = sent["messages"][0]["text"].as_str().unwrap();
    assert!(opening.contains("/screening/open#token=") && opening.contains("Reply 1"));
    // The link of the opening, and of the acknowledgement, opens the page.
    for message in [0, 1] {
        let text = sent["messages"][message]["text"].as_str().unwrap();
        assert_eq!(
            page_of(&world, text).await["ai_review"],
            "declined",
            "{text}"
        );
    }
    // The provider's IDs encode the number, and none is kept.
    let stored = world
        .text("SELECT string_agg(row_to_json(m)::text, '') FROM messaging_messages m")
        .await;
    assert!(!stored.contains("wamid"));
    workers.shutdown().await.unwrap();
}

/// The page read with the token of the link in `text`, as the candidate's browser sends it.
async fn page_of(world: &World, text: &str) -> Value {
    let (_, rest) = text
        .split_once("/screening/open#token=")
        .expect("the message carries the link");
    let token: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .collect();
    let mut request = Request::get("/v1/screening/current")
        .header("authorization", format!("Screening {token}"))
        .body(Body::empty())
        .unwrap();
    request = common::from_peer(request, "203.0.113.9");
    let response = world.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "{text}");
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

/// Criterion 5: the button of the opening grants only for an enrolled number.
#[tokio::test]
async fn the_opening_button_grants_only_for_an_enrolled_number() {
    for enrolled in [true, false] {
        let world = World::screening().await;
        let application = world.application("a@example.test").await;
        if enrolled {
            world
                .fixture
                .run(
                    "UPDATE candidates SET phone_enrolled_at = now(),
                         phone_enrollment_seq = nextval('identity_order_seq')",
                )
                .await;
        }
        let (workers, mut listener, queues) = workers(&world).await;
        world
            .fixture
            .start(&queues, application, ChannelKind::Whatsapp, true)
            .await
            .unwrap();
        delivered(&mut listener, 1).await;
        world
            .accept(&world.message(taps("1", world.last_sent())).await)
            .await;
        delivered(&mut listener, 2).await;

        let grants = world
            .fixture
            .count("SELECT count(*) FROM privacy_consents WHERE source = 'screening'")
            .await;
        let review = world
            .text("SELECT ai_review || coalesce(':' || ai_review_refusal, '') FROM messaging_sessions")
            .await;
        let acknowledgement = world.inspector.sent()[1].text.clone();
        if enrolled {
            assert_eq!((grants, review.as_str()), (2, "granted"));
        } else {
            assert_eq!((grants, review.as_str()), (0, "declined:number_unverified"));
            assert!(acknowledgement.contains("verified"), "{acknowledgement}");
            assert!(acknowledgement.contains("/screening/open#token="));
        }
        workers.shutdown().await.unwrap();
    }
}

/// A candidate who allowed AI review over WhatsApp is erased by staff and through the portal.
#[tokio::test]
async fn a_candidate_who_allowed_ai_review_over_whatsapp_can_be_erased() {
    for through_portal in [false, true] {
        let world = World::screening().await;
        let application = world.application("a@example.test").await;
        world
            .fixture
            .run(
                "UPDATE candidates SET phone_enrolled_at = now(),
                     phone_enrollment_seq = nextval('identity_order_seq')",
            )
            .await;
        let queue = RecordingQueue::default();
        let started = world
            .fixture
            .start(&queue, application, ChannelKind::Whatsapp, true)
            .await
            .unwrap();
        assert_eq!(
            world.deliver(started.opening, &Instant::now).await,
            Outcome::Sent
        );
        world
            .accept(&world.message(taps("1", world.last_sent())).await)
            .await;
        let fixture = &world.fixture;
        let grants = "SELECT count(*) FROM privacy_consents
             WHERE source = 'screening' AND action = 'granted'";
        assert_eq!(fixture.count(grants).await, 2);
        let candidate =
            ats_core::ids::CandidateId::from_uuid(fixture.uuid("SELECT id FROM candidates").await);

        let response = if through_portal {
            let (_, token) = testing::insert_portal_session(
                &fixture.pool,
                fixture.org,
                fixture.unit,
                candidate,
                "link@ats.veytor.test",
                start_time(),
            )
            .await;
            let me = common::portal::portal_call(
                &world.router,
                "GET",
                "/v1/portal/me",
                token.cookie_value(),
                None,
            )
            .await;
            common::portal::portal_call(
                &world.router,
                "POST",
                "/v1/portal/erasure",
                token.cookie_value(),
                Some(json!({
                    "confirm": true,
                    "session_reference": me.json()["session_reference"],
                })),
            )
            .await
        } else {
            let owner = testing::insert_user(
                &fixture.pool,
                fixture.org,
                "owner@erasure.example",
                OrgRole::Owner,
                None,
            )
            .await;
            let token = session_for(&fixture.pool, fixture.org, owner).await;
            let path = format!(
                "/v1/business-units/{}/candidates/{}/erasure",
                fixture.unit,
                candidate.as_uuid()
            );
            call(
                &world.router,
                "POST",
                &path,
                &token,
                Some(json!({ "confirm": true })),
            )
            .await
        };

        assert!(response.status.is_success(), "{}", response.text);
        assert!(
            response.json()["request_id"].is_string(),
            "{}",
            response.text
        );
        assert_eq!(
            fixture
                .count("SELECT count(*) FROM privacy_consents WHERE action = 'withdrawn'")
                .await,
            2
        );
    }
}

const AI: [&str; 2] = ["ai_scoring", "interview_recording"];

/// An opened screening of a candidate who tapped `button` under the opening, when there is one.
/// It returns the world, the session, and the candidate's ID.
async fn chosen(button: Option<&str>, enrolled: bool) -> (World, Uuid, Uuid) {
    let world = World::screening().await;
    let application = world.application("a@example.test").await;
    // Before the start: a proof older than the enrollment grants nothing.
    if enrolled {
        world
            .fixture
            .run(
                "UPDATE candidates SET phone_enrolled_at = now(),
                     phone_enrollment_seq = nextval('identity_order_seq')",
            )
            .await;
    }
    let queue = RecordingQueue::default();
    let started = world
        .fixture
        .start(&queue, application, ChannelKind::Whatsapp, true)
        .await
        .unwrap();
    assert_eq!(
        world.deliver(started.opening, &Instant::now).await,
        Outcome::Sent
    );
    if let Some(button) = button {
        world
            .accept(&world.message(taps(button, world.last_sent())).await)
            .await;
    }
    let session = world
        .fixture
        .uuid("SELECT id FROM messaging_sessions")
        .await;
    let candidate = world
        .fixture
        .uuid("SELECT candidate_id FROM messaging_sessions")
        .await;
    (world, session, candidate)
}

async fn page(world: &World, session: Uuid) -> Value {
    let link = format!(
        "/screening/open#token={}",
        world.fixture.page_key.page_token(session).expose()
    );
    page_of(world, &link).await
}

async fn portal(world: &World, candidate: Uuid) -> String {
    let (_, token) = common::portal::insert_portal_session(
        &world.fixture.pool,
        world.fixture.org,
        world.fixture.unit,
        CandidateId::from_uuid(candidate),
        "page-read@ats.veytor.test",
        world.clock.now(),
    )
    .await;
    token.cookie_value().to_owned()
}

/// A decision in the privacy portal, on the notice the portal shows.
async fn decide(world: &World, token: &str, purpose: &str, action: &str) {
    let me = common::portal::portal_call(&world.router, "GET", "/v1/portal/me", token, None)
        .await
        .json();
    let notice = &me["notices"][purpose];
    let answer = common::portal::portal_call(
        &world.router,
        "PUT",
        &format!("/v1/portal/consents/{purpose}"),
        token,
        Some(json!({
            "action": action,
            "notice_version": notice["version"],
            "notice_sha256": notice["sha256"],
        })),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.json());
}

#[tokio::test]
async fn the_page_lists_the_ai_consents_that_were_withdrawn_after_the_choice() {
    for first in AI {
        let (world, session, candidate) = chosen(Some("1"), true).await;
        let body = page(&world, session).await;
        assert_eq!(body["ai_review"], "granted");
        assert_eq!(body["ai_consents_ended"], json!([]));

        let token = portal(&world, candidate).await;
        decide(&world, &token, first, "withdraw").await;
        let body = page(&world, session).await;
        assert_eq!(body["ai_review"], "granted");
        assert_eq!(body["ai_consents_ended"], json!([first]));

        let second = AI.into_iter().find(|purpose| *purpose != first).unwrap();
        decide(&world, &token, second, "withdraw").await;
        assert_eq!(page(&world, session).await["ai_consents_ended"], json!(AI));

        // Granted again elsewhere: active, so it is not listed.
        decide(&world, &token, first, "grant").await;
        assert_eq!(
            page(&world, session).await["ai_consents_ended"],
            json!([second])
        );
    }
}

/// No AI notice sets an expiry today, so the ledger row that carries one is written directly.
#[tokio::test]
async fn the_page_lists_an_expired_ai_consent() {
    let (world, session, _) = chosen(Some("1"), true).await;
    let expiry = world.clock.now() + jiff::SignedDuration::from_hours(1);
    world
        .fixture
        .run(&format!(
            "INSERT INTO privacy_consents
             SELECT (jsonb_populate_record(c, jsonb_build_object('id', gen_random_uuid(),
                 'occurred_at', c.occurred_at + interval '1 microsecond',
                 'expires_at', '{expiry}'))).*
             FROM privacy_consents c WHERE c.purpose = 'ai_scoring'"
        ))
        .await;
    assert_eq!(page(&world, session).await["ai_consents_ended"], json!([]));
    world.clock.advance(Duration::from_secs(3600));
    assert_eq!(
        page(&world, session).await["ai_consents_ended"],
        json!(["ai_scoring"])
    );
}

/// Only a recorded grant can end: every other state lists nothing, though no consent is active.
#[tokio::test]
async fn the_page_lists_no_ended_consent_without_a_recorded_grant() {
    for (button, enrolled, review, refusal) in [
        (None, true, "pending", None),
        (Some("2"), true, "declined", None),
        (Some("1"), false, "declined", Some("number_unverified")),
    ] {
        let (world, session, _) = chosen(button, enrolled).await;
        let body = page(&world, session).await;
        assert_eq!(body["ai_review"], review);
        assert_eq!(body["ai_review_refusal"], json!(refusal));
        assert_eq!(body["ai_consents_ended"], json!([]), "{review}");
    }
}

/// A consent writer holds the candidate's row `FOR UPDATE`: the read does not wait for it, and
/// writes nothing.
#[tokio::test]
async fn the_page_read_waits_for_no_consent_writer_and_writes_nothing() {
    let (world, session, _) = chosen(Some("1"), true).await;
    let versions = "SELECT string_agg(v, ',' ORDER BY v) FROM (
        SELECT 's' || xmin::text AS v FROM messaging_sessions
        UNION ALL SELECT 'c' || xmin::text || xmax::text FROM candidates
        UNION ALL SELECT 'p' || xmin::text FROM privacy_consents
        UNION ALL SELECT 'a' || xmin::text FROM audit_logs) rows";
    let before = world.text(versions).await;
    assert_eq!(page(&world, session).await["ai_consents_ended"], json!([]));
    assert_eq!(world.text(versions).await, before);

    let mut writer = world.fixture.begin().await;
    sqlx::query("SELECT id FROM candidates FOR UPDATE")
        .execute(&mut *writer)
        .await
        .unwrap();
    // A read that waited would answer 503 at the page's lock timeout.
    assert_eq!(page(&world, session).await["ai_consents_ended"], json!([]));
    writer.rollback().await.unwrap();
}

/// Criterion 5: a `1` that does not answer this session's opening grants nothing.
#[tokio::test]
async fn an_unbound_one_is_ignored() {
    let world = World::screening().await;
    let other = world.application("b@example.test").await;
    world
        .fixture
        .run("UPDATE candidates SET phone = '+15557770000'")
        .await;
    let queue = RecordingQueue::default();
    let second = world
        .fixture
        .start(&queue, other, ChannelKind::Whatsapp, true)
        .await
        .unwrap();
    assert_eq!(
        world.deliver(second.opening, &Instant::now).await,
        Outcome::Sent
    );
    let foreign_opening = world.last_sent();
    // The other candidate chooses, and is asked its first question.
    let choice = Inbound {
        from: "+15557770000".to_owned(),
        ..taps("2", foreign_opening.clone())
    };
    world.accept(&world.message(choice).await).await;
    drain(&world).await;
    let foreign_question = world.last_sent();
    world.opened().await;

    for context in [None, Some(foreign_opening), Some(foreign_question)] {
        let reply = Inbound {
            context,
            ..says("1")
        };
        world.accept(&world.message(reply).await).await;
        // The opening is asked again; send it, so the next reply is judged on arrival.
        drain(&world).await;
    }
    assert_eq!(
        world
            .text(
                "SELECT string_agg(role, ',') FROM messaging_messages WHERE direction = 'inbound'
                 AND candidate_id = (SELECT id FROM candidates WHERE phone = '+15551230000')"
            )
            .await,
        "ignored,ignored,ignored"
    );
    assert_eq!(
        world
            .fixture
            .count("SELECT count(*) FROM privacy_consents")
            .await,
        0
    );
}

/// Criterion 5: other kinds are kept without a body, and another number's changes are not read.
#[tokio::test]
async fn other_kinds_are_ignored_and_another_number_is_not_read() {
    let world = World::screening().await;
    world.opened().await;
    for kind in ["image", "document", "location", "reaction"] {
        let inbound = Inbound {
            kind: Some(kind.to_owned()),
            ..Inbound::default()
        };
        world.accept(&world.message(inbound).await).await;
    }
    assert_eq!(
        world
            .text(
                "SELECT count(*) || ':' || count(body) || ':' || min(role)
                 FROM messaging_messages WHERE direction = 'inbound'"
            )
            .await,
        "4:0:ignored"
    );

    let mut elsewhere = world.message(says("STOP")).await;
    elsewhere.body = String::from_utf8(elsewhere.body)
        .unwrap()
        .replace(r#""phone_number_id":"100""#, r#""phone_number_id":"999""#)
        .into_bytes();
    elsewhere.signature = sign(SECRET, &elsewhere.body);
    let before = world.fixture.rows_written().await;
    world.accept(&elsewhere).await;
    assert_eq!(world.fixture.rows_written().await, before);
}

/// Criterion 2: every failure is the same `401` and writes nothing.
#[tokio::test]
async fn only_a_valid_signature_is_accepted() {
    let world = World::screening().await;
    world.opened().await;
    let good = world.message(says("hello")).await;
    let account = good.account_id.clone();
    let before = world.fixture.rows_written().await;

    let mut changed_body = good.body.clone();
    *changed_body.last_mut().unwrap() ^= 1;
    let digit = good.signature.chars().last().unwrap();
    let other = if digit == '0' { '1' } else { '0' };
    let changed_digit = format!("{}{other}", &good.signature[..good.signature.len() - 1]);
    let refused = world
        .post(&account, &changed_body, Some(&good.signature))
        .await;
    assert_eq!(refused.0, StatusCode::UNAUTHORIZED);
    assert!(
        refused
            .1
            .contains("urn:talvoro:problem:webhook-signature-invalid")
    );
    let unknown = Uuid::new_v4().to_string();
    for (account, body, signature) in [
        (&account, &good.body, Some(changed_digit.as_str())),
        (&account, &good.body, Some(&good.signature[..40])),
        (&account, &good.body, Some(&good.signature[7..])),
        (&account, &good.body, None),
        (&unknown, &good.body, Some(good.signature.as_str())),
        // Not parsed before the check: a wrong signature, not a bad request.
        (
            &account,
            &b"not json".to_vec(),
            Some(good.signature.as_str()),
        ),
    ] {
        let (status, text) = world.post(account, body, signature).await;
        assert_eq!(
            (status, text.replace(account.as_str(), &good.account_id)),
            refused
        );
    }
    assert_eq!(world.fixture.rows_written().await, before);

    let large = vec![b' '; 1024 * 1024 + 1];
    let (status, _) = world.post(&account, &large, None).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);

    let upper = format!("sha256={}", good.signature[7..].to_uppercase());
    assert_eq!(
        world.post(&account, &good.body, Some(&upper)).await.0,
        StatusCode::OK
    );
    assert!(world.fixture.rows_written().await > before);

    world
        .fixture
        .run("UPDATE messaging_channel_accounts SET status = 'disabled'")
        .await;
    let answer = world
        .post(&account, &good.body, Some(&good.signature))
        .await;
    assert_eq!(answer, refused);
}

#[tokio::test]
async fn the_handshake_returns_the_challenge_for_the_right_token() {
    let world = World::screening().await;
    let account = world.account_id().await;
    for (id, token, expected) in [
        (account.clone(), VERIFY_TOKEN, StatusCode::OK),
        (account.clone(), "wrong", StatusCode::UNAUTHORIZED),
        (
            Uuid::new_v4().to_string(),
            VERIFY_TOKEN,
            StatusCode::UNAUTHORIZED,
        ),
    ] {
        let uri = format!(
            "/v1/webhooks/messaging/whatsapp_cloud/{id}?hub.mode=subscribe&hub.verify_token={token}&hub.challenge=abc123"
        );
        let response = world
            .router
            .clone()
            .oneshot(Request::get(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
        if expected == StatusCode::OK {
            let body = response.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(body.as_ref(), b"abc123");
        }
    }
}

/// A claim inside the window that would be sent after it closes is not sent; the next claim
/// sends the resume template (spec §7.7).
#[tokio::test]
async fn a_window_that_closes_between_claim_and_dispatch_sends_the_template() {
    let world = World::screening().await;
    world.opened().await;
    world
        .accept(&world.message(taps("2", world.last_sent())).await)
        .await;
    let question: Uuid = world
        .fixture
        .uuid(
            "SELECT id FROM messaging_messages
             WHERE delivery_status = 'pending' AND role = 'consent_ack'",
        )
        .await;
    world
        .fixture
        .run("UPDATE messaging_sessions SET last_inbound_at = now() - interval '24 hours' + interval '20 seconds'")
        .await;

    // The clock moves ten seconds between the claim and the dispatch.
    let start = Instant::now();
    let calls = std::sync::atomic::AtomicU64::new(0);
    let clock = move || {
        let later = calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            .min(1);
        start + Duration::from_secs(10 * later)
    };
    let sends = world.inspector.sent().len();
    assert_eq!(world.deliver(question, &clock).await, Outcome::Retry);
    assert_eq!(world.inspector.sent().len(), sends);

    world
        .fixture
        .run(
            "UPDATE messaging_sessions SET last_inbound_at = now() - interval '24 hours';
             ",
        )
        .await;
    world
        .fixture
        .run(
            "UPDATE messaging_messages SET claimed_until = now() WHERE delivery_status = 'sending'",
        )
        .await;
    assert_eq!(
        world.deliver(question, &Instant::now).await,
        Outcome::Skipped
    );
    let resume: Uuid = world
        .fixture
        .uuid("SELECT id FROM messaging_messages WHERE role = 'resume'")
        .await;
    assert_eq!(world.deliver(resume, &Instant::now).await, Outcome::Sent);
    let sent = world.inspector.sent();
    assert_eq!(sent.len(), sends + 1);
    assert_eq!(sent[sends].payload["template"]["name"], "resume");
    assert_eq!(page_of(&world, &sent[sends].text).await["open"], true);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Spec §7.7: the adapter sends free-form only strictly inside 24 hours, and a template
    /// whenever.
    #[test]
    fn free_form_leaves_only_inside_the_window(
        micros in prop_oneof![Just(0_i64), -5_i64..=5, -3_600_000_000_i64..=3_600_000_000],
        template in any::<bool>(),
    ) {
        const DAY: i64 = 86_400_000_000;
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let inspector = Inspector::start(vec![provider()]).await.unwrap();
            let graph = inspector.graph_url();
            let settings = GraphSettings::from_lookup(&|name| {
                (name == "WHATSAPP_GRAPH_BASE_URL").then(|| graph.clone())
            })
            .unwrap();
            let adapter = WhatsappCloud::direct(settings, None).unwrap();
            let account = ats_core::messaging::ChannelAccount {
                id: ats_core::ids::ChannelAccountId::new(),
                kind: ChannelKind::Whatsapp,
                sender_id: "100".to_owned(),
                provider_account_id: "200".to_owned(),
                access_secret: Secret::new(SECRET.to_owned()),
                webhook_secret: None,
            };
            let last = jiff::Timestamp::from_second(1_700_000_000).unwrap();
            let now = jiff::Timestamp::from_microsecond(
                last.as_microsecond() + DAY + micros,
            )
            .unwrap();
            let decision = window::outbound_kind(now, Some(last), adapter.capabilities());
            let body = if template {
                OutboundBody::Template {
                    name: RESUME.to_owned(),
                    language: "en_US".to_owned(),
                    parameters: Vec::new(),
                    buttons: Vec::new(),
                }
            } else {
                OutboundBody::Text(Secret::new("hi".to_owned()))
            };
            let message = OutboundMessage { recipient: Secret::new(PHONE.to_owned()), body };
            let sent = adapter.send(Some(&account), &message, decision).await;
            if template || micros < 0 {
                prop_assert!(sent.is_ok());
                prop_assert_eq!(inspector.sent().len(), 1);
            } else {
                prop_assert_eq!(decision, WindowDecision::TemplateRequired);
                prop_assert_eq!(
                    sent.err(),
                    Some(SendFailure::Permanent { code: "template_required" })
                );
                prop_assert!(inspector.sent().is_empty());
            }
            Ok(())
        })?;
    }
}

/// What a delivery of webhooks leaves behind, without the identifiers of one database.
async fn state_of(world: &World) -> String {
    let mut state = String::new();
    for sql in [
        "SELECT coalesce(string_agg(concat_ws(':', status, turn, ai_review, resume_pending), ';'), '')
         FROM messaging_sessions",
        "SELECT coalesce(string_agg(concat_ws(':', direction, role, turn, counted, body,
             delivery_status), ';' ORDER BY direction, role, turn, body, delivery_status), '')
         FROM messaging_messages",
        "SELECT count(*)::text FROM messaging_suppressions",
        "SELECT coalesce(string_agg(task_queue_name, ';' ORDER BY task_queue_name), '')
         FROM underway.task",
    ] {
        state.push_str(&world.text(sql).await);
        state.push('\n');
    }
    state
}

/// The distinct deliveries of a case, built by one world: messages and receipts.
async fn deliveries(world: &World, kinds: &[u8]) -> Vec<Webhook> {
    let opening = world.last_sent();
    let account = world.account_id().await;
    let mut webhooks = Vec::new();
    for kind in kinds {
        let receipt = |status: &str, error_code: Option<i64>| {
            world
                .inspector
                .receipt_webhook(&Receipt {
                    account_id: account.clone(),
                    phone_number_id: None,
                    message_id: opening.clone(),
                    status: status.to_owned(),
                    error_code,
                })
                .unwrap()
        };
        webhooks.push(match kind {
            0 => world.message(taps("2", opening.clone())).await,
            1 => world.message(says("An answer.")).await,
            2 => world.message(says("STOP")).await,
            3 => {
                let image = Inbound {
                    kind: Some("image".to_owned()),
                    ..Inbound::default()
                };
                world.message(image).await
            }
            4 => receipt("delivered", None),
            5 => receipt("read", None),
            6 => receipt("failed", None),
            _ => receipt("failed", Some(131_050)),
        });
    }
    webhooks
}

/// One request that carries the events of several.
fn batch(webhooks: &[&Webhook]) -> (Vec<u8>, String) {
    let mut entries = Vec::new();
    for webhook in webhooks {
        let body: Value = serde_json::from_slice(&webhook.body).unwrap();
        entries.extend(body["entry"].as_array().unwrap().clone());
    }
    let body = json!({ "object": "whatsapp_business_account", "entry": entries })
        .to_string()
        .into_bytes();
    let signature = sign(SECRET, &body);
    (body, signature)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(6))]

    /// Spec §7.6 (criterion 3): duplicates, reorders, and batches leave what delivering each
    /// once, in the order of its first arrival, leaves; an altered byte writes nothing.
    #[test]
    fn replayed_webhooks_change_nothing(
        kinds in proptest::collection::vec(0_u8..8, 1..7),
        order in proptest::collection::vec((any::<prop::sample::Index>(), 1_usize..4), 1..20),
        groups in proptest::collection::vec(1_usize..4, 1..10),
        altered in any::<prop::sample::Index>(),
    ) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let replayed = World::screening().await;
            replayed.opened().await;
            let webhooks = deliveries(&replayed, &kinds).await;
            let mut sequence = Vec::new();
            for (index, repeat) in &order {
                let index = index.index(webhooks.len());
                sequence.extend(std::iter::repeat_n(index, *repeat));
            }
            let mut first = Vec::new();
            for index in &sequence {
                if !first.contains(index) {
                    first.push(*index);
                }
            }

            let account = replayed.account_id().await;
            let (mut body, signature) = batch(&[&webhooks[sequence[0]]]);
            let before = state_of(&replayed).await;
            let at = altered.index(body.len());
            body[at] ^= 1;
            let (status, _) = replayed.post(&account, &body, Some(&signature)).await;
            prop_assert_eq!(status, StatusCode::UNAUTHORIZED);
            prop_assert_eq!(state_of(&replayed).await, before);

            let mut rest = sequence.as_slice();
            for size in groups.iter().cycle() {
                if rest.is_empty() {
                    break;
                }
                let (group, after) = rest.split_at((*size).min(rest.len()));
                rest = after;
                let group: Vec<&Webhook> = group.iter().map(|i| &webhooks[*i]).collect();
                let (body, signature) = batch(&group);
                let (status, text) = replayed.post(&account, &body, Some(&signature)).await;
                prop_assert_eq!(status, StatusCode::OK, "{}", text);
            }

            let once = World::screening().await;
            once.opened().await;
            let webhooks = deliveries(&once, &kinds).await;
            for index in &first {
                once.accept(&webhooks[*index]).await;
            }
            prop_assert_eq!(state_of(&replayed).await, state_of(&once).await);
            Ok(())
        })?;
    }
}

/// Criterion 5, the template check of spec §7.3.
#[tokio::test]
async fn an_account_whose_opening_is_not_the_documented_one_is_refused() {
    let mut reworded = WhatsappAccount::new("100", "300", "other-token", SECRET);
    reworded.templates[0]["components"][0]["text"] = json!("Buy now");
    let world = World::new(vec![
        WhatsappAccount::new("100", "200", SECRET, SECRET),
        reworded,
    ])
    .await;
    let admin = testing::insert_user(
        &world.fixture.pool,
        world.fixture.org,
        "admin@example.com",
        OrgRole::Admin,
        None,
    )
    .await;
    let admin = session_for(&world.fixture.pool, world.fixture.org, admin).await;
    let languages = json!({ "en-US": "en_US", "pt-BR": "pt_BR" });
    let account = |name: &str| {
        json!({
            "kind": "whatsapp", "display_name": "WhatsApp", "sender_id": "100",
            "provider_account_id": "200", "access_secret": SECRET,
            "webhook_secret": base64::engine::general_purpose::STANDARD.encode([3u8; 32]),
            "templates": { "opening": { "name": name, "languages": languages } },
        })
    };
    let count = "SELECT count(*) FROM messaging_channel_accounts";
    let refused = async |name: &str| {
        let response = call(
            &world.router,
            "POST",
            "/v1/messaging/accounts",
            &admin,
            Some(account(name)),
        )
        .await;
        assert_eq!(response.status, 422, "{}", response.text);
        assert!(response.text.contains("/templates/opening/languages/en-US"));
    };

    refused("missing").await;
    for change in ["body", "buttons"] {
        let mut templates = documented_templates();
        for template in &mut templates {
            if change == "body" {
                template["components"][0]["text"] = json!("Buy now");
            } else {
                template["components"].as_array_mut().unwrap().truncate(1);
            }
        }
        world.inspector.set_templates("200", templates);
        refused(OPENING).await;
    }
    assert_eq!(world.fixture.count(count).await, 0);

    world.inspector.set_templates("200", documented_templates());
    let created = call(
        &world.router,
        "POST",
        "/v1/messaging/accounts",
        &admin,
        Some(account(OPENING)),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let id = created.json()["id"].as_str().unwrap().to_owned();
    let stored = "SELECT provider_account_id || verification_revision
                  FROM messaging_channel_accounts";
    let before = world.text(stored).await;
    // The same template name, in a business account where it says something else.
    let patch = json!({ "provider_account_id": "300", "access_secret": "other-token" });
    let response = call(
        &world.router,
        "PATCH",
        &format!("/v1/messaging/accounts/{id}"),
        &admin,
        Some(patch),
    )
    .await;
    assert_eq!(response.status, 422, "{}", response.text);
    assert_eq!(world.text(stored).await, before);
}

/// Criterion 4: the documented template bodies are the packs' texts.
#[test]
fn the_deployment_page_lists_every_template_body() {
    let page = include_str!("../../../docs/deployment/messaging.md");
    for template in documented_templates() {
        let body = template["components"][0]["text"].as_str().unwrap();
        assert!(page.contains(body), "{body}");
    }
}

/// Spec §7.8: a prompt that the provider reports as failed ends the session.
#[tokio::test]
async fn a_failed_receipt_of_the_current_prompt_ends_the_session() {
    let world = World::screening().await;
    world.opened().await;
    let receipt = world
        .inspector
        .receipt_webhook(&Receipt {
            account_id: world.account_id().await,
            phone_number_id: None,
            message_id: world.last_sent(),
            status: "failed".to_owned(),
            error_code: None,
        })
        .unwrap();
    world.accept(&receipt).await;
    assert_eq!(
        world
            .text("SELECT status || ':' || end_reason FROM messaging_sessions")
            .await,
        "expired:delivery_failed"
    );
}

/// The reply of a Brazilian mobile arrives without its ninth digit, stop keywords included; a
/// landline is read as written.
#[tokio::test]
async fn a_brazilian_mobile_is_matched_without_its_ninth_digit() {
    let world = World::screening().await;
    let application = world.application("a@example.test").await;
    world
        .fixture
        .run("UPDATE candidates SET phone = '+5534991234567'")
        .await;
    let queue = RecordingQueue::default();
    let started = world
        .fixture
        .start(&queue, application, ChannelKind::Whatsapp, true)
        .await
        .unwrap();
    assert_eq!(
        world.deliver(started.opening, &Instant::now).await,
        Outcome::Sent
    );
    let from = |number: &str, inbound: Inbound| Inbound {
        from: number.to_owned(),
        ..inbound
    };
    let answer = from("+553491234567", taps("2", world.last_sent()));
    world.accept(&world.message(answer).await).await;
    assert_eq!(
        world
            .fixture
            .count("SELECT count(*) FROM messaging_messages WHERE direction = 'inbound'")
            .await,
        1
    );
    let stop = from("+553491234567", says("PARAR"));
    world.accept(&world.message(stop).await).await;
    assert_eq!(
        world.text("SELECT status FROM messaging_sessions").await,
        "opted_out"
    );
    let digest = |number: &str| {
        hex::encode(world.fixture.hash_key.address_digest(
            world.fixture.org,
            ChannelKind::Whatsapp,
            number,
        ))
    };
    assert_eq!(
        world
            .text("SELECT encode(address_hash, 'hex') FROM messaging_suppressions")
            .await,
        digest("+5534991234567")
    );
    assert_ne!(digest("+553432123456"), digest("+5534932123456"));
}

/// An opt-out the provider reports by receipt, about the current prompt or an older message.
#[tokio::test]
async fn an_opt_out_reported_by_receipt_suppresses_and_ends_the_session() {
    for older in [false, true] {
        let world = World::screening().await;
        world.opened().await;
        let opening = world.last_sent();
        if older {
            world
                .accept(&world.message(taps("2", opening.clone())).await)
                .await;
            let question = world
                .fixture
                .uuid("SELECT id FROM messaging_messages WHERE delivery_status = 'pending'")
                .await;
            assert_eq!(world.deliver(question, &Instant::now).await, Outcome::Sent);
        }
        let receipt = world
            .inspector
            .receipt_webhook(&Receipt {
                account_id: world.account_id().await,
                phone_number_id: None,
                message_id: opening,
                status: "failed".to_owned(),
                error_code: Some(131_050),
            })
            .unwrap();
        world.accept(&receipt).await;
        let outcome = "SELECT concat_ws(':', s.status, m.delivery_status, m.outcome_code,
                (SELECT string_agg(source, ',') FROM messaging_suppressions))
            FROM messaging_sessions s
            JOIN messaging_messages m ON m.session_id = s.id AND m.role = 'opening'";
        assert_eq!(
            world.text(outcome).await,
            "opted_out:failed:suppressed:provider"
        );
        let before = state_of(&world).await;
        world.accept(&receipt).await;
        assert_eq!(state_of(&world).await, before, "older: {older}");
    }
}

/// The adapter, stopped between the provider accepting a message and the result being recorded.
struct Held {
    adapter: Arc<WhatsappCloud>,
    accepted: Notify,
    record: Notify,
}

impl MessagingChannel for Held {
    fn kind(&self) -> ChannelKind {
        self.adapter.kind()
    }

    fn capabilities(&self) -> Capabilities {
        self.adapter.capabilities()
    }

    fn send<'a>(
        &'a self,
        account: Option<&'a ChannelAccount>,
        message: &'a OutboundMessage,
        window: WindowDecision,
    ) -> BoxFuture<'a, SendResult> {
        Box::pin(async move {
            let sent = self.adapter.send(account, message, window).await;
            self.accepted.notify_one();
            self.record.notified().await;
            sent
        })
    }

    fn fetch_media<'a>(
        &'a self,
        account: &'a ChannelAccount,
        media: &'a MediaRef,
    ) -> BoxFuture<'a, Result<AudioMedia, MediaError>> {
        self.adapter.fetch_media(account, media)
    }
}

/// A world whose opening is at the provider, with its result not yet recorded while `during`
/// runs. `during` records it by notifying `record` and awaiting `recorded`.
async fn while_sending<F>(during: F)
where
    F: AsyncFnOnce(&World, &Held, Pin<&mut (dyn Future<Output = Outcome> + Send)>),
{
    let world = World::screening().await;
    let application = world.application("a@example.test").await;
    let queue = RecordingQueue::default();
    let started = world
        .fixture
        .start(&queue, application, ChannelKind::Whatsapp, true)
        .await
        .unwrap();
    let held = Arc::new(Held {
        adapter: world.adapter.clone(),
        accepted: Notify::new(),
        record: Notify::new(),
    });
    let channel: Arc<dyn MessagingChannel> = held.clone();
    let mut delivery = pin!(world.deliver_through(channel, started.opening, &Instant::now));
    tokio::select! {
        outcome = &mut delivery => panic!("the delivery ended early: {outcome:?}"),
        () = held.accepted.notified() => {}
    }
    during(&world, &held, delivery).await;
}

async fn receipt_of(world: &World, message_id: String, status: &str, code: Option<i64>) -> Webhook {
    world
        .inspector
        .receipt_webhook(&Receipt {
            account_id: world.account_id().await,
            phone_number_id: None,
            message_id,
            status: status.to_owned(),
            error_code: code,
        })
        .unwrap()
}

async fn post_status(world: &World, webhook: &Webhook) -> StatusCode {
    world
        .post(&webhook.account_id, &webhook.body, Some(&webhook.signature))
        .await
        .0
}

const OPTED_OUT: &str = "SELECT concat_ws(':', status,
    (SELECT string_agg(source, ',') FROM messaging_suppressions)) FROM messaging_sessions";

/// The receipt of a message whose send is not recorded yet is asked for again, and applies then.
#[tokio::test]
async fn an_opt_out_receipt_that_arrives_before_the_send_is_recorded_is_retried() {
    while_sending(async |world, held, delivery| {
        let opt_out = receipt_of(world, world.last_sent(), "failed", Some(131_050)).await;
        for status in ["sent", "delivered", "read"] {
            let receipt = receipt_of(world, world.last_sent(), status, None).await;
            assert_eq!(post_status(world, &receipt).await, StatusCode::OK);
        }
        let before = world.fixture.rows_written().await;
        assert_eq!(
            post_status(world, &opt_out).await,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(world.fixture.rows_written().await, before);

        held.record.notify_one();
        assert_eq!(delivery.await, Outcome::Sent);
        world.accept(&opt_out).await;
        assert_eq!(world.text(OPTED_OUT).await, "opted_out:provider");
    })
    .await;
}

/// The other events of the webhook are applied, once, however often the provider repeats it.
#[tokio::test]
async fn the_events_beside_an_early_receipt_are_stored_once() {
    while_sending(async |world, held, delivery| {
        let early = receipt_of(world, world.last_sent(), "failed", None).await;
        let inbound = world.message(says("hello")).await;
        let (body, signature) = batch(&[&early, &inbound]);
        let account = world.account_id().await;
        let inbound_rows = "SELECT count(*) FROM messaging_messages WHERE direction = 'inbound'";
        let (status, _) = world.post(&account, &body, Some(&signature)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(world.fixture.count(inbound_rows).await, 1);

        held.record.notify_one();
        delivery.await;
        let (status, text) = world.post(&account, &body, Some(&signature)).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(world.fixture.count(inbound_rows).await, 1);
    })
    .await;
}

/// Nothing is being sent, so a receipt for a message Veytor never sent is not asked for again.
#[tokio::test]
async fn a_failed_receipt_of_an_unknown_message_is_ignored_when_nothing_is_being_sent() {
    let world = World::screening().await;
    world.opened().await;
    let before = world.fixture.rows_written().await;
    for code in [None, Some(131_050)] {
        let receipt = receipt_of(&world, "wamid.never".to_owned(), "failed", code).await;
        world.accept(&receipt).await;
    }
    assert_eq!(world.fixture.rows_written().await, before);
}

/// The send commits between the receipt's look at the message and its look for a send.
#[tokio::test]
async fn a_send_recorded_while_its_receipt_is_read_still_opts_out() {
    while_sending(async |world, held, delivery| {
        let opt_out = receipt_of(world, world.last_sent(), "failed", Some(131_050)).await;
        let account = WebhookAccount::load(
            &world.fixture.pool,
            ChannelAccountId::from_uuid(world.account_id().await.parse().unwrap()),
        )
        .await
        .unwrap()
        .unwrap();
        let events = whatsapp_webhook::parse(&opt_out.body, "200", "100");
        let queue = RecordingQueue::default();
        let turns = RecordingTurns::default();
        let services = Services {
            hash_key: &world.fixture.hash_key,
            delivery: &queue,
            turns: &turns,
            page_key: &world.fixture.page_key,
            resumes: ats_core::testing::resumes::unread_hooks(),
        };
        let delivery = tokio::sync::Mutex::new(Some(delivery));
        let record = || -> BoxFuture<'_, ()> {
            Box::pin(async {
                let delivery = delivery.lock().await.take().expect("one unknown receipt");
                held.record.notify_one();
                assert_eq!(delivery.await, Outcome::Sent);
            })
        };
        let applied = ingress::ingest_pausing(
            &world.fixture.pool,
            &services,
            Duration::from_secs(5),
            &account,
            events,
            &record,
        )
        .await
        .unwrap();
        assert_eq!(applied, Ingest::Accepted);
        assert_eq!(world.text(OPTED_OUT).await, "opted_out:provider");
    })
    .await;
}

/// A NUL character, which `PostgreSQL` refuses, does not hold up the webhook it came in.
#[tokio::test]
async fn a_message_with_a_nul_character_is_stored_without_it() {
    let world = World::screening().await;
    world.opened().await;
    let first = world.message(says("first\0 answer")).await;
    let second = world.message(says("second answer")).await;
    let (body, signature) = batch(&[&first, &second]);
    let (status, text) = world
        .post(&world.account_id().await, &body, Some(&signature))
        .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(
        world
            .fixture
            .count("SELECT count(*) FROM messaging_messages WHERE direction = 'inbound'")
            .await,
        2
    );
}
