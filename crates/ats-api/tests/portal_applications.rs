//! `GET /v1/portal/applications` (resume matching spec §§7.9, 7.10): what each session reads,
//! and when a stored explanation is shown, withheld or left out.

mod common;

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use ats_core::ai::{
    Clock, CredentialResolver, EndpointSource, GatewaySettings, InMemoryUsageStore, LlmGateway,
    ProviderConfig, ProviderKind, StaticCredentialResolver,
};
use ats_core::country_packs::Purpose;
use ats_core::fit::{
    Citation, CurrentInput, ExplanationDimension, ExplanationEvidence, ExplanationItem,
    ExplanationOutcome, ExplanationPolarity, NewExplanation, StoreResult,
    current_explanation_input, store_explanation,
};
use ats_core::identity::{CodeMessage, RecordingCodeChannel};
use ats_core::ids::{CandidateId, UserId};
use ats_core::privacy::consents::ConsentAction;
use ats_core::secret::Secret;
use ats_core::tenancy::TenantTx;
use ats_core::testing;
use ats_core::testing::ai_feature::{append_consent, try_insert_ai_audit_row};
use axum::Router;
use common::portal::{create_candidate, insert_portal_session, portal_call, portal_request};
use common::team::{Org, org};
use common::{AuthApp, TestResponse, send};
use serde_json::{Value, json};
use uuid::Uuid;

const PHONE: &str = "+14155550100";
const EMAIL: &str = "ana@example.com";
/// Only the stored statement and quote hold it.
const CANARY: &str = "Zyxwvu";
const URI: &str = "/v1/portal/applications";

fn next_peer() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let n = NEXT.fetch_add(1, Ordering::SeqCst);
    format!("198.54.{}.{}", (n >> 8) & 255, n & 255)
}

/// A gateway whose embedding configuration is of `model`.
fn gateway(app: &AuthApp, model: &str) -> LlmGateway {
    LlmGateway::new(
        GatewaySettings::default(),
        Arc::new(resolver(model)),
        Arc::new(InMemoryUsageStore::new()),
        app.clock.clone() as Arc<dyn Clock>,
    )
}

fn resolver(model: &str) -> StaticCredentialResolver {
    StaticCredentialResolver::new(ProviderConfig {
        provider: ProviderKind::Fake,
        base_url: None,
        endpoint_source: EndpointSource::Operator,
        model: "fake-model".to_owned(),
        api_key: Secret::default(),
        embedding_model: Some(model.to_owned()),
        account_generation: None,
    })
}

struct Fixture {
    app: AuthApp,
    org: Org,
    channel: Arc<RecordingCodeChannel>,
    router: Router,
    candidate: CandidateId,
    phone_revision: i64,
    application: Uuid,
    job: Uuid,
    criterion: Uuid,
    entry: Uuid,
}

/// A candidate with one application to an open job that shows explanations, a parsed resume
/// received by email, an active grant and a stored explanation.
async fn fixture() -> Fixture {
    let f = unexplained().await;
    f.store().await;
    f
}

async fn unexplained() -> Fixture {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let channel = Arc::new(RecordingCodeChannel::new());
    let router =
        app.router_with_code_channel_and_gateway(channel.clone(), gateway(&app, "fake-embed"));
    let created = create_candidate(
        &app,
        &org.owner_token,
        org.unit,
        json!({ "full_name": "Ana Souza", "email": EMAIL, "phone": PHONE }),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let candidate = CandidateId::from_uuid(created.json()["id"].as_str().unwrap().parse().unwrap());
    let phone_revision = created.json()["phone_revision"].as_i64().unwrap();
    let inserted = testing::pipeline::insert_application(
        &app.pool,
        org.id,
        org.unit,
        candidate,
        UserId::from_uuid(org.owner.as_uuid()),
        app.clock.now(),
    )
    .await;
    let criterion = Uuid::new_v4();
    let mut f = Fixture {
        app,
        org,
        channel,
        router,
        candidate,
        phone_revision,
        application: inserted.application_id,
        job: inserted.job_id,
        criterion,
        entry: Uuid::nil(),
    };
    let requirements = json!({ "criteria": [{
        "id": criterion, "name": "Rust", "description": "Services", "weight": 100,
        "must_have": false,
    }] });
    f.sql(&format!(
        "UPDATE jobs SET status = 'open', opened_at = now(), title = 'Rust Engineer',
             description = 'Builds services', candidate_explanation_visible = true,
             requirements_json = '{requirements}' WHERE id = '{}'",
        f.job
    ))
    .await;
    f.resume("Built services in Rust").await;
    let consent = f.consent(ConsentAction::Granted).await;
    f.sql(&format!(
        "UPDATE resume_parses SET consent_grant_id = '{consent}'"
    ))
    .await;
    try_insert_ai_audit_row(
        &f.app.pool,
        f.org.id,
        f.org.unit,
        candidate,
        ats_core::ids::ConsentId::from_uuid(consent),
    )
    .await
    .expect("an audit entry");
    f.entry = f.one("SELECT id FROM ai_scoring_audit_logs").await;
    f
}

impl Fixture {
    async fn sql(&self, statement: &str) {
        let mut tx = self.app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(statement).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn one(&self, statement: &str) -> Uuid {
        let mut tx = self.app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        let value = sqlx::query_scalar(statement)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        value
    }

    /// A newer accepted resume of the application, received from the candidate's address now.
    async fn resume(&self, text: &str) {
        let document = Uuid::new_v4();
        let email: String = {
            let mut tx = self.app.pool.begin().await.unwrap();
            sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query_scalar("SELECT email FROM candidates")
                .fetch_one(&mut *tx)
                .await
                .unwrap()
        };
        let digest = hex::encode(
            testing::digest_keys()
                .proof_key_digest(
                    self.org.id,
                    ats_core::candidates::identity::ProofKind::Email,
                    &email,
                )
                .to_array(),
        );
        let (org, unit, candidate) = (self.org.id.as_uuid(), self.org.unit, self.candidate);
        self.sql(&format!(
            "INSERT INTO candidate_documents (id, organization_id, business_unit_id,
                 candidate_id, application_id, kind, object_key, content_kind, size_bytes,
                 sha256, created_at, channel, review_status, sender_key_digest)
             VALUES ('{document}', '{org}', '{unit}', '{candidate}', '{}', 'resume',
                 '{org}/resumes/{document}', 'pdf', 10,
                 encode(sha256(convert_to('{document}', 'UTF8')), 'hex'), clock_timestamp(),
                 'inbound_email', 'accepted', decode('{digest}', 'hex'))",
            self.application
        ))
        .await;
        self.sql(&format!(
            "INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id,
                 document_id, status, extractor, parser_version, source_text,
                 source_text_sha256, parsed_profile_json, consent_grant_id, received_on,
                 created_at, completed_at)
             SELECT gen_random_uuid(), '{org}', '{unit}', '{candidate}', '{document}',
                 'succeeded', 'pdf_text', '1', '{text}', sha256(convert_to('{text}', 'UTF8')),
                 '{{}}', coalesce((SELECT id FROM privacy_consents
                     WHERE purpose = 'ai_scoring' ORDER BY occurred_at DESC LIMIT 1),
                     gen_random_uuid()), current_date, clock_timestamp(), clock_timestamp()"
        ))
        .await;
    }

    async fn consent(&self, action: ConsentAction) -> Uuid {
        self.app.clock.advance(std::time::Duration::from_secs(1));
        append_consent(
            &self.app.pool,
            self.org.id,
            self.org.unit,
            self.candidate,
            Purpose::AiScoring,
            action,
            1,
            None,
            self.app.clock.now(),
        )
        .await
        .id
        .as_uuid()
    }

    /// Stores the explanation of the application's current input, under the active grant.
    async fn store(&self) {
        let grant = self
            .one(
                "SELECT id FROM privacy_consents WHERE purpose = 'ai_scoring'
                 ORDER BY occurred_at DESC LIMIT 1",
            )
            .await;
        let items = vec![
            ExplanationItem {
                criterion_id: self.criterion,
                dimension: ExplanationDimension::SkillRelevance,
                polarity: ExplanationPolarity::Supporting,
                statement: format!("{CANARY} statement of {}", self.application),
                evidence: ExplanationEvidence::Verified,
                citation: Some(Citation::Resume {
                    page: 1,
                    start: 0,
                    end: 5,
                    quote: format!("{CANARY} quote"),
                }),
            },
            ExplanationItem {
                criterion_id: self.criterion,
                dimension: ExplanationDimension::ExperienceRelevance,
                polarity: ExplanationPolarity::Unverified,
                statement: "Not found".to_owned(),
                evidence: ExplanationEvidence::Unverified,
                citation: Some(Citation::Resume {
                    page: 1,
                    start: 0,
                    end: 5,
                    quote: "invented words".to_owned(),
                }),
            },
        ];
        let mut tx = testing::tenant_tx(&self.app.pool, self.org.id).await;
        let input = self.current_input(&mut tx).await;
        let stored = store_explanation(
            &mut tx,
            self.org.unit,
            &NewExplanation {
                application_id: self.application,
                input_hash: input.input_hash,
                resume_parse_id: input.resume_parse_id,
                outcome: ExplanationOutcome::Succeeded {
                    items: &items,
                    downgraded_count: 1,
                    consent_grant_id: grant,
                    ai_audit_entry_id: self.entry,
                },
            },
            self.app.clock.now(),
        )
        .await
        .unwrap();
        assert_eq!(stored, StoreResult::Stored);
        tx.commit().await.unwrap();
    }

    /// Another application of the candidate, to a job that shows explanations, with a parsed
    /// resume. It becomes the one `store` and `resume` work on.
    async fn apply(&mut self) -> Uuid {
        let inserted = testing::pipeline::insert_application(
            &self.app.pool,
            self.org.id,
            self.org.unit,
            self.candidate,
            UserId::from_uuid(self.org.owner.as_uuid()),
            self.app.clock.now(),
        )
        .await;
        (self.application, self.job) = (inserted.application_id, inserted.job_id);
        self.sql(&format!(
            "UPDATE jobs SET status = 'open', opened_at = now(), title = 'Rust Engineer',
                 description = 'Builds services', candidate_explanation_visible = true,
                 requirements_json = (SELECT requirements_json FROM jobs
                     WHERE requirements_json::text LIKE '%{}%' LIMIT 1)
             WHERE id = '{}'",
            self.criterion, self.job
        ))
        .await;
        self.resume("Built services in Rust").await;
        self.application
    }

    /// Stores a failed explanation of the application's current input.
    async fn store_failed(&self) {
        let mut tx = testing::tenant_tx(&self.app.pool, self.org.id).await;
        let input = self.current_input(&mut tx).await;
        let stored = store_explanation(
            &mut tx,
            self.org.unit,
            &NewExplanation {
                application_id: self.application,
                input_hash: input.input_hash,
                resume_parse_id: input.resume_parse_id,
                outcome: ExplanationOutcome::Failed {
                    failure_code: "provider_error",
                },
            },
            self.app.clock.now(),
        )
        .await
        .unwrap();
        assert_eq!(stored, StoreResult::Stored);
        tx.commit().await.unwrap();
    }

    async fn current_input(&self, tx: &mut TenantTx) -> CurrentInput {
        let support = resolver("fake-embed")
            .embedding_support(tx, false)
            .await
            .unwrap();
        current_explanation_input(
            tx,
            &testing::digest_keys(),
            &support,
            self.org.unit,
            self.application,
        )
        .await
        .unwrap()
        .expect("a current input")
    }

    /// The statements one read of the list runs.
    async fn statements_of_a_read(&self, cookie: &str) -> (u64, Value) {
        let start = STATEMENTS.get();
        let response = self.read(cookie).await;
        let ran = STATEMENTS.get() - start;
        assert_eq!(response.status, 200, "{}", response.text);
        (ran, response.json())
    }

    /// An email link session, opened now.
    async fn link(&self) -> String {
        let (_, token) = insert_portal_session(
            &self.app.pool,
            self.org.id,
            self.org.unit,
            self.candidate,
            "evidence@example.com",
            self.app.clock.now(),
        )
        .await;
        token.cookie_value().to_owned()
    }

    /// Files a human review on the entry and returns the request's ID.
    async fn file_review(&self, cookie: &str) -> Value {
        let mut request = portal_request(
            "POST",
            "/v1/portal/requests",
            Some(cookie),
            Some(&json!({
                "kind": "human_review",
                "message": "Please look again.",
                "ai_audit_entry_id": self.entry,
            })),
            &next_peer(),
        );
        request.headers_mut().insert(
            "idempotency-key",
            Uuid::new_v4().to_string().parse().unwrap(),
        );
        let filed = send(&self.router, request).await;
        assert_eq!(filed.status, 201, "{}", filed.text);
        filed.json()["id"].clone()
    }

    async fn read(&self, cookie: &str) -> TestResponse {
        portal_call(&self.router, "GET", URI, cookie, None).await
    }

    async fn list(&self) -> Value {
        let response = self.read(&self.link().await).await;
        assert_eq!(response.status, 200, "{}", response.text);
        response.json()
    }

    async fn correct_email(&self, email: &str) {
        let response = common::call(
            &self.router,
            "PATCH",
            &format!(
                "/v1/business-units/{}/candidates/{}",
                self.org.unit, self.candidate
            ),
            &self.org.owner_token,
            Some(json!({ "email": email })),
        )
        .await;
        assert_eq!(response.status, 200, "{}", response.text);
    }

    async fn enroll(&self) {
        let response = common::call(
            &self.router,
            "POST",
            &format!(
                "/v1/business-units/{}/candidates/{}/phone-enrollment",
                self.org.unit, self.candidate
            ),
            &self.org.owner_token,
            Some(json!({
                "received_via": "in_person",
                "received_on": self.app.clock.now().to_string()[..10],
                "identity_checked": true, "phone_checked": true,
                "phone_revision": self.phone_revision,
            })),
        )
        .await;
        assert_eq!(response.status, 200, "{}", response.text);
    }

    /// Signs in by code and returns the session cookie.
    async fn phone(&self) -> String {
        let accepted = send(
            &self.router,
            portal_request(
                "POST",
                "/v1/portal/codes",
                None,
                Some(&json!({ "organization_slug": "acme", "phone": PHONE })),
                &next_peer(),
            ),
        )
        .await;
        assert_eq!(accepted.status, 202, "{}", accepted.text);
        self.app.background.idle().await;
        let code = match &self.channel.sent().last().expect("a code").message {
            CodeMessage::Code { code, .. } => code.clone(),
            other => panic!("unexpected message {other:?}"),
        };
        let verified = send(
            &self.router,
            portal_request(
                "POST",
                "/v1/portal/codes/verify",
                None,
                Some(&json!({
                    "challenge_token": accepted.json()["challenge_token"],
                    "code": code,
                })),
                &next_peer(),
            ),
        )
        .await;
        assert_eq!(verified.status, 200, "{}", verified.text);
        verified.portal_cookie()
    }
}

thread_local! {
    /// The statements this test's thread has run (a test runs on one thread).
    static STATEMENTS: Cell<u64> = const { Cell::new(0) };
}

struct StatementCounter;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for StatementCounter {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().target() == "sqlx::query" {
            STATEMENTS.set(STATEMENTS.get() + 1);
        }
    }
}

/// Counts every statement sqlx runs, whichever module wrote it.
fn count_statements() {
    use tracing_subscriber::Layer as _;
    use tracing_subscriber::layer::SubscriberExt as _;
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let counter = StatementCounter.with_filter(
            tracing_subscriber::filter::Targets::new()
                .with_target("sqlx::query", tracing::Level::DEBUG),
        );
        tracing::subscriber::set_global_default(tracing_subscriber::registry().with(counter))
            .expect("one global subscriber");
    });
}

/// The statement of the evaluation shown for `application`, or `None` without one.
fn statement_of(list: &Value, application: Uuid) -> Option<String> {
    let item = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == application.to_string())
        .unwrap_or_else(|| panic!("no application {application}: {list}"));
    item["evaluation"]["criteria"][0]["statement"]
        .as_str()
        .map(str::to_owned)
}

/// The one row has no evaluation, and nothing was left out.
fn assert_not_shown(list: &Value) {
    assert_eq!(list["items"].as_array().unwrap().len(), 1, "{list}");
    assert_eq!(list["items"][0]["evaluation"], Value::Null, "{list}");
    assert_eq!(list["status"], "complete", "{list}");
    assert_eq!(list["omitted"], json!([]), "{list}");
}

fn assert_withheld(list: &Value) {
    assert_eq!(list["items"][0]["evaluation"], Value::Null, "{list}");
    assert_eq!(list["status"], "partial", "{list}");
    assert_eq!(
        list["omitted"],
        json!([{
            "section": "application_fit_evaluations",
            "count": 1,
            "reason": "confirmed_under_previous_address",
        }])
    );
    assert!(!list.to_string().contains(CANARY), "{list}");
}

fn keys(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::Object(members) => {
            for (key, value) in members {
                found.push(key.clone());
                keys(value, found);
            }
        }
        Value::Array(entries) => entries.iter().for_each(|entry| keys(entry, found)),
        _ => {}
    }
}

#[tokio::test]
async fn an_email_link_session_reads_the_explanation_in_plain_language() {
    let f = fixture().await;
    let list = f.list().await;
    let row = &list["items"][0];
    assert_eq!(row["id"], f.application.to_string());
    assert_eq!(row["job"], json!({ "title": "Rust Engineer" }));
    let evaluation = &row["evaluation"];
    assert_eq!(
        evaluation["ai_audit_entry_id"],
        f.entry.to_string(),
        "{list}"
    );
    assert!(evaluation["evaluated_at"].is_string());
    assert_eq!(evaluation["human_review"], Value::Null);
    assert_eq!(evaluation["criteria"][0]["name"], "Rust");
    assert_eq!(
        evaluation["criteria"][0]["quote"],
        format!("{CANARY} quote")
    );
    // A downgraded item shows its statement and never its quote.
    assert_eq!(evaluation["criteria"][1]["polarity"], "unverified");
    assert_eq!(evaluation["criteria"][1]["statement"], "Not found");
    assert_eq!(evaluation["criteria"][1]["quote"], Value::Null);
    assert!(!list.to_string().contains("invented words"), "{list}");
    let mut found = Vec::new();
    keys(&list, &mut found);
    for key in found {
        for word in ["score", "tier", "weight", "rank"] {
            assert!(!key.contains(word), "{key}");
        }
    }
}

#[tokio::test]
async fn the_candidates_review_request_is_shown_with_its_status() {
    let f = fixture().await;
    let cookie = f.link().await;
    let filed = f.file_review(&cookie).await;
    let review = &f.list().await["items"][0]["evaluation"]["human_review"];
    assert_eq!(review["request_id"], filed);
    assert_eq!(review["status"], "open");
}

/// A staff upload is under no address, so its explanation stays. The request on it is bound to
/// the key of the session that filed it.
#[tokio::test]
async fn a_review_request_filed_under_a_previous_address_is_not_shown() {
    let f = fixture().await;
    f.sql("UPDATE candidate_documents SET channel = 'staff_upload', sender_key_digest = NULL")
        .await;
    let cookie = f.link().await;
    let filed = f.file_review(&cookie).await;

    f.correct_email("ana.new@example.com").await;
    let list = f.list().await;
    let evaluation = &list["items"][0]["evaluation"];
    assert!(evaluation.is_object(), "{list}");
    assert_eq!(evaluation["human_review"], Value::Null, "{list}");
    assert_eq!(list["status"], "complete", "{list}");

    f.correct_email(EMAIL).await;
    let review = &f.list().await["items"][0]["evaluation"]["human_review"];
    assert_eq!(review["request_id"], filed);
}

#[tokio::test]
async fn nothing_is_shown_while_the_job_hides_explanations() {
    let f = fixture().await;
    f.sql("UPDATE jobs SET candidate_explanation_visible = false")
        .await;
    assert_not_shown(&f.list().await);
}

#[tokio::test]
async fn nothing_is_shown_without_active_consent() {
    let f = fixture().await;
    f.consent(ConsentAction::Withdrawn).await;
    assert_not_shown(&f.list().await);
}

#[tokio::test]
async fn nothing_is_shown_without_a_stored_explanation() {
    let f = unexplained().await;
    assert_not_shown(&f.list().await);
}

#[tokio::test]
async fn nothing_is_shown_from_an_earlier_grant() {
    let f = fixture().await;
    f.consent(ConsentAction::Granted).await;
    assert_not_shown(&f.list().await);
}

#[tokio::test]
async fn a_changed_description_makes_the_explanation_stale() {
    let f = fixture().await;
    f.sql("UPDATE jobs SET description = 'Builds other services'")
        .await;
    assert_not_shown(&f.list().await);
}

#[tokio::test]
async fn changed_criteria_make_the_explanation_stale() {
    let f = fixture().await;
    f.sql(
        "UPDATE jobs SET requirements_json =
             jsonb_set(requirements_json, '{criteria,0,name}', '\"Go\"')",
    )
    .await;
    assert_not_shown(&f.list().await);
}

#[tokio::test]
async fn a_changed_embedding_configuration_makes_the_explanation_stale() {
    let mut f = fixture().await;
    assert_ne!(f.list().await["items"][0]["evaluation"], Value::Null);
    let other = gateway(&f.app, "other-embed");
    f.router = f
        .app
        .router_with_code_channel_and_gateway(f.channel.clone(), other);
    assert_not_shown(&f.list().await);
}

#[tokio::test]
async fn a_new_parse_makes_the_explanation_stale() {
    let f = fixture().await;
    f.resume("Built services in Rust and Go").await;
    assert_not_shown(&f.list().await);
}

#[tokio::test]
async fn a_draft_title_is_nowhere_in_the_response() {
    let f = fixture().await;
    f.sql("UPDATE jobs SET status = 'draft'").await;
    f.sql("UPDATE jobs SET title = 'Unapproved title'").await;
    let list = f.list().await;
    assert_eq!(list["items"][0]["job"]["title"], "Rust Engineer");
    assert!(!list.to_string().contains("Unapproved"), "{list}");
}

#[tokio::test]
async fn a_corrected_email_withholds_the_explanation_until_it_is_corrected_back() {
    let f = fixture().await;
    f.correct_email("ana.new@example.com").await;
    assert_withheld(&f.list().await);
    f.correct_email(EMAIL).await;
    assert!(f.list().await["items"][0]["evaluation"].is_object());
}

#[tokio::test]
async fn a_renewed_grant_does_not_bring_a_withheld_explanation_back() {
    let f = fixture().await;
    f.correct_email("ana.new@example.com").await;
    f.consent(ConsentAction::Granted).await;
    assert_withheld(&f.list().await);
}

#[tokio::test]
async fn a_current_replacement_does_not_hide_that_one_was_withheld() {
    let f = fixture().await;
    f.correct_email("ana.new@example.com").await;
    f.resume("Built other services").await;
    assert_withheld(&f.list().await);
}

/// Nothing was left out for the address when the explanation would not be shown anyway.
#[tokio::test]
async fn a_hidden_explanation_under_a_previous_address_is_not_reported_as_withheld() {
    let f = fixture().await;
    f.correct_email("ana.new@example.com").await;
    f.sql("UPDATE jobs SET candidate_explanation_visible = false")
        .await;
    assert_not_shown(&f.list().await);
}

#[tokio::test]
async fn an_explanation_without_consent_under_a_previous_address_is_not_reported_as_withheld() {
    let f = fixture().await;
    f.correct_email("ana.new@example.com").await;
    f.consent(ConsentAction::Withdrawn).await;
    assert_not_shown(&f.list().await);
}

#[tokio::test]
async fn an_enrolled_phone_reads_the_rows_without_an_evaluation() {
    let f = fixture().await;
    f.enroll().await;
    let response = f.read(&f.phone().await).await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_not_shown(&response.json());
    assert_eq!(response.json()["items"][0]["job"]["title"], "Rust Engineer");
    assert!(!response.text.contains(CANARY), "{}", response.text);
    // Also when a link session would read `partial`.
    f.correct_email("ana.new@example.com").await;
    let response = f.read(&f.phone().await).await;
    assert_not_shown(&response.json());
}

#[tokio::test]
async fn an_unenrolled_phone_reads_no_application() {
    let f = fixture().await;
    let created_at = f.list().await["items"][0]["created_at"]
        .as_str()
        .unwrap()
        .to_owned();
    let response = f.read(&f.phone().await).await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(
        response.json(),
        json!({ "items": [], "status": "complete", "omitted": [] })
    );
    for hidden in [
        CANARY.to_owned(),
        "Rust Engineer".to_owned(),
        f.application.to_string(),
        created_at,
    ] {
        assert!(!response.text.contains(&hidden), "{hidden}");
    }
}

#[tokio::test]
async fn only_a_portal_session_reads_the_route() {
    let f = fixture().await;
    let cookie = f.link().await;
    let anonymous = send(
        &f.router,
        portal_request("GET", URI, None, None, &next_peer()),
    )
    .await;
    assert_eq!(anonymous.status, 401, "{}", anonymous.text);
    let mut request = portal_request("GET", URI, Some(&cookie), None, &next_peer());
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {}", f.org.owner_token).parse().unwrap(),
    );
    let bearer = send(&f.router, request).await;
    assert_eq!(bearer.status, 401, "{}", bearer.text);
}

#[tokio::test]
async fn a_session_of_another_organization_reads_none_of_these_applications() {
    let f = fixture().await;
    let other = org(&f.app, "globex").await;
    let created = create_candidate(
        &f.app,
        &other.owner_token,
        other.unit,
        json!({ "full_name": "Ana Souza", "email": EMAIL }),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let candidate = CandidateId::from_uuid(created.json()["id"].as_str().unwrap().parse().unwrap());
    let (_, token) = insert_portal_session(
        &f.app.pool,
        other.id,
        other.unit,
        candidate,
        "evidence@example.com",
        f.app.clock.now(),
    )
    .await;
    let response = f.read(token.cookie_value()).await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.json()["items"], json!([]));
}

/// The job's setting alone shows and hides the stored explanation: it changes nothing stored.
#[tokio::test]
async fn the_visibility_setting_hides_and_shows_the_stored_explanation() {
    let f = fixture().await;
    let explanations = testing::snapshot(&f.app.pool, "fit_explanations").await;
    assert!(!explanations.is_empty());
    let settings = format!(
        "/v1/business-units/{}/jobs/{}/match-settings",
        f.org.unit, f.job
    );
    let cookie = f.link().await;
    let mut body = common::call(&f.router, "GET", &settings, &f.org.owner_token, None)
        .await
        .json();
    let body = body.as_object_mut().expect("the settings");
    body.remove("similarity");
    body.remove("seniority_levels");
    body.remove("version");

    for visible in [true, false, true] {
        body.insert("candidate_explanation_visible".to_owned(), json!(visible));
        let saved = common::call(
            &f.router,
            "PUT",
            &settings,
            &f.org.owner_token,
            Some(Value::Object(body.clone())),
        )
        .await;
        assert_eq!(saved.status, 200, "{}", saved.text);
        let list = f.read(&cookie).await;
        assert_eq!(list.status, 200, "{}", list.text);
        let evaluation = &list.json()["items"][0]["evaluation"];
        assert_eq!(!evaluation.is_null(), visible, "{}", list.text);
    }

    assert_eq!(
        testing::snapshot(&f.app.pool, "fit_explanations").await,
        explanations
    );
}

#[tokio::test]
async fn the_list_runs_the_same_statements_however_many_applications_it_explains() {
    count_statements();
    let mut f = fixture().await;
    f.apply().await;
    f.store().await;
    let cookie = f.link().await;
    // The first read of a session may write its activity.
    f.read(&cookie).await;
    let (of_two, list) = f.statements_of_a_read(&cookie).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 2, "{list}");
    for _ in 2..10 {
        f.apply().await;
        f.store().await;
    }
    let (of_ten, list) = f.statements_of_a_read(&cookie).await;
    let items = list["items"].as_array().unwrap();
    assert_eq!(items.len(), 10, "{list}");
    assert!(
        items.iter().all(|item| item["evaluation"].is_object()),
        "{list}"
    );
    assert!(of_two > 0);
    assert_eq!(of_ten, of_two);
}

#[tokio::test]
async fn each_application_gets_its_own_current_explanation_or_none() {
    let mut f = unexplained().await;
    let earlier_grant = f.application;
    f.store().await;
    f.consent(ConsentAction::Withdrawn).await;
    f.consent(ConsentAction::Granted).await;
    let current = f.apply().await;
    f.store().await;
    let another = f.apply().await;
    f.store().await;
    let stale = f.apply().await;
    f.store().await;
    f.sql(&format!(
        "UPDATE jobs SET description = 'Runs services' WHERE id = '{}'",
        f.job
    ))
    .await;
    let failed = f.apply().await;
    f.store_failed().await;
    let hidden = f.apply().await;
    f.store().await;
    f.sql(&format!(
        "UPDATE jobs SET candidate_explanation_visible = false WHERE id = '{}'",
        f.job
    ))
    .await;

    let list = f.list().await;

    for application in [current, another] {
        assert_eq!(
            statement_of(&list, application),
            Some(format!("{CANARY} statement of {application}")),
            "{list}"
        );
    }
    for application in [earlier_grant, stale, failed, hidden] {
        assert_eq!(statement_of(&list, application), None, "{list}");
    }
    assert_eq!(list["status"], "complete", "{list}");

    f.correct_email("ana.souza@example.com").await;
    let list = f.list().await;
    assert!(!list.to_string().contains(CANARY), "{list}");
    // The four succeeded explanations of applications that show them.
    assert_eq!(list["omitted"][0]["count"], 4, "{list}");
}
