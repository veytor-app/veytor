//! The streamed candidate export (ADR 0012 section 6): bounded pages, the authority checked at
//! every page and at the finalization, retries, redelivery and the lock order of the writers.

mod common;

use std::sync::Arc;

use ats_core::ai::{Clock, FakeProvider};
use ats_core::auth::OrgRole;
use ats_core::auth::sessions::{self, StaffPrincipal};
use ats_core::country_packs::Purpose;
use ats_core::email::RecordingEmailSender;
use ats_core::ids::{CandidateId, UserId};
use ats_core::portal::PortalPrincipal;
use ats_core::privacy::ExportAudience;
use ats_core::privacy::audit::Actor;
use ats_core::privacy::consents::ConsentAction;
use ats_core::privacy::erasure::{Erasure, Requester};
use ats_core::privacy::export::{self, Caller, Export, ExportError, ExportFor};
use ats_core::privacy::registry::{CandidateRef, ExportContext, PrivacyError};
use ats_core::repo;
use ats_core::repo::reports;
use ats_core::tenancy::TenantTx;
use ats_core::testing;
use ats_core::testing::ai_feature::{self, ScoreOutcome, ScoringFeature, append_consent};
use axum::body::Body;
use axum::http::Request;
use common::portal::{create_candidate, insert_portal_session, portal_call, portal_request};
use common::team::{Org, org, public_post, recorded_token};
use common::{AuthApp, PEER, TestResponse, call, session_request};
use futures_util::TryStreamExt as _;
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tower::ServiceExt as _;

const PAGE: usize = 500;

struct World {
    app: AuthApp,
    mail: Arc<RecordingEmailSender>,
    org: Org,
    /// An admin other than the owner, who runs the staff exports.
    admin: UserId,
    admin_token: String,
    admin_principal: StaffPrincipal,
    id: CandidateId,
    cookie: String,
    portal_principal: PortalPrincipal,
}

const PHONE: &str = "+14155550100";

const ADMIN_EMAIL: &str = "admin@example.com";

/// A candidate with `entries` AI audit entries: one scored, the rest copies of it, each a second
/// older than the one before.
async fn world(entries: usize) -> World {
    let mail = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(mail.clone()).await;
    let org = org(&app, "streams").await;
    let admin = testing::insert_user(&app.pool, org.id, ADMIN_EMAIL, OrgRole::Admin, None).await;
    let token = testing::insert_session(&app.pool, org.id, admin, app.clock.now()).await;
    let admin_principal = sessions::resolve(&app.pool, &token, app.clock.now())
        .await
        .unwrap()
        .unwrap()
        .1
        .unwrap();
    let created = create_candidate(
        &app,
        &org.owner_token,
        org.unit,
        json!({ "full_name": "Ana Example", "email": "ana@example.com", "phone": PHONE,
                "country_code": "BR" }),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let id = CandidateId::from_uuid(serde_json::from_value(created.json()["id"].clone()).unwrap());
    let (_, portal) = insert_portal_session(
        &app.pool,
        org.id,
        org.unit,
        id,
        "stream-session@example.com",
        app.clock.now(),
    )
    .await;
    let portal_principal = ats_core::portal::sessions::authenticate(
        &app.pool,
        &testing::digest_keys(),
        &portal,
        app.clock.as_ref(),
    )
    .await
    .unwrap()
    .unwrap();
    let world = World {
        portal_principal,
        admin_token: token.cookie_value().to_owned(),
        cookie: portal.cookie_value().to_owned(),
        app,
        mail,
        org,
        admin,
        admin_principal,
        id,
    };
    if entries > 0 {
        world.consent(ConsentAction::Granted).await;
        world.score().await;
        world.copy_entries(entries - 1).await;
    }
    world
}

/// A download read one part at a time.
struct Download {
    status: u16,
    body: Body,
    received: Vec<u8>,
}

impl Download {
    /// The next part: the number of evaluations in it, or `None` when the document ended.
    async fn next(&mut self) -> Option<Result<usize, ()>> {
        match self.body.frame().await? {
            Ok(frame) => {
                let bytes = frame.into_data().expect("data");
                self.received.extend_from_slice(&bytes);
                Some(Ok(String::from_utf8_lossy(&bytes)
                    .matches("\"prompt_version\"")
                    .count()))
            }
            Err(_) => Some(Err(())),
        }
    }

    /// The whole document and the most evaluations any part of it held.
    async fn finish(mut self) -> (Value, usize) {
        let mut largest = 0;
        while let Some(part) = self.next().await {
            largest = largest.max(part.expect("the stream was not interrupted"));
        }
        let document = serde_json::from_slice(&self.received).expect("a whole document");
        (document, largest)
    }

    /// The stream stops here: an error, and what was received is not a document.
    async fn assert_interrupted(mut self) {
        assert_eq!(self.next().await, Some(Err(())));
        assert!(serde_json::from_slice::<Value>(&self.received).is_err());
    }
}

impl World {
    async fn consent(&self, action: ConsentAction) {
        append_consent(
            &self.app.pool,
            self.org.id,
            self.org.unit,
            self.id,
            Purpose::AiScoring,
            action,
            1,
            None,
            self.app.clock.now(),
        )
        .await;
    }

    async fn score(&self) {
        let fake = Arc::new(FakeProvider::new());
        fake.respond_for(
            ai_feature::LLM_PURPOSE,
            json!({ "score": 75, "citations": ["Name: Ana Example"] }),
        );
        let feature = ScoringFeature::new(
            self.app.pool.clone(),
            ai_feature::fake_gateway(fake, self.app.clock.clone()),
            self.app.clock.clone(),
        );
        let scored = feature
            .score(self.org.id, self.org.unit, self.id, Actor::System)
            .await
            .unwrap();
        assert!(matches!(scored, ScoreOutcome::Stored(_)));
    }

    async fn sql(&self, sql: &str) {
        let mut tx = testing::tenant_tx(&self.app.pool, self.org.id).await;
        testing::execute_plain(&mut tx, sql).await;
        tx.commit().await.unwrap();
    }

    async fn copy_entries(&self, copies: usize) {
        self.sql(&format!(
            "INSERT INTO ai_scoring_audit_logs
                 (id, organization_id, business_unit_id, candidate_id, purpose, consent_id,
                  feature, llm_purpose, provider, model, prompt_version, weights, input_digest,
                  payload_digest, usage_record_id, request_id, occurred_at, chain_version,
                  chain_seq, prev_hash, row_hash)
             SELECT gen_random_uuid(), organization_id, business_unit_id, candidate_id, purpose,
                    consent_id, feature, llm_purpose, provider, model, prompt_version, weights,
                    input_digest, payload_digest, usage_record_id, request_id,
                    occurred_at - g * interval '1 second', chain_version, chain_seq + g,
                    prev_hash, row_hash
             FROM ai_scoring_audit_logs, generate_series(1, {copies}) g"
        ))
        .await;
        self.sql(
            "INSERT INTO ai_audit_payloads
                 (entry_id, organization_id, business_unit_id, candidate_id, outcome, salt)
             SELECT l.id, p.organization_id, p.business_unit_id, p.candidate_id, p.outcome, p.salt
             FROM ai_audit_payloads p, ai_scoring_audit_logs l
             WHERE l.id <> p.entry_id",
        )
        .await;
        self.sql("ANALYZE ai_scoring_audit_logs").await;
        self.sql("ANALYZE ai_audit_payloads").await;
    }

    async fn open(&self, request: Request<Body>) -> Download {
        let response = self.app.router.clone().oneshot(request).await.unwrap();
        Download {
            status: response.status().as_u16(),
            body: response.into_body(),
            received: Vec::new(),
        }
    }

    async fn portal_download(&self) -> Download {
        let download = self
            .open(portal_request(
                "GET",
                "/v1/portal/export",
                Some(&self.cookie),
                None,
                PEER,
            ))
            .await;
        assert_eq!(download.status, 200);
        download
    }

    async fn confirm_download(&self, request: &str) -> Download {
        let path = format!("/v1/portal/requests/{request}/confirm");
        let body = json!({ "confirm": true });
        let download = self
            .open(portal_request(
                "POST",
                &path,
                Some(&self.cookie),
                Some(&body),
                PEER,
            ))
            .await;
        assert_eq!(download.status, 200);
        download
    }

    fn staff_path(&self) -> String {
        format!(
            "/v1/business-units/{}/candidates/{}/export",
            self.org.unit, self.id
        )
    }

    async fn staff_download(&self, request: Option<&str>) -> Download {
        let body = request.map(|id| json!({ "privacy_request_id": id }));
        self.open(session_request(
            "POST",
            &self.staff_path(),
            Some(&self.admin_token),
            body.as_ref(),
        ))
        .await
    }

    async fn audited(&self, action: &str) -> usize {
        testing::snapshot(&self.app.pool, "audit_logs")
            .await
            .iter()
            .filter(|row| row.contains(&format!("\"{action}\"")))
            .count()
    }

    /// The export requests, as stored.
    async fn requests(&self) -> Vec<Value> {
        testing::snapshot(&self.app.pool, "privacy_requests")
            .await
            .iter()
            .map(|row| serde_json::from_str::<Value>(row).unwrap())
            .filter(|row| row["kind"] == "export")
            .collect()
    }

    async fn erase(&self) -> TestResponse {
        let path = format!(
            "/v1/business-units/{}/candidates/{}/erasure",
            self.org.unit, self.id
        );
        call(
            &self.app.router,
            "POST",
            &path,
            &self.org.owner_token,
            Some(json!({ "confirm": true })),
        )
        .await
    }
}

#[tokio::test]
async fn a_long_history_is_exported_whole_and_read_by_its_indexes() {
    const ENTRIES: usize = 100_003;
    let w = world(ENTRIES).await;

    let (document, largest) = w.portal_download().await.finish().await;
    assert_eq!(largest, PAGE, "no transaction reads more than a page");
    assert_eq!(
        document["ai_evaluations"].as_array().unwrap().len(),
        ENTRIES
    );
    assert_eq!(document["status"], "complete");
    assert_eq!(
        document["ai_evaluations"][ENTRIES - 1]["outcome"]["score"],
        75
    );

    let explain = async |query: &str, numbers: &[i64]| {
        let mut tx = testing::tenant_tx(&w.app.pool, w.org.id).await;
        let plan = testing::explain_candidate_read(&mut tx, query, w.org.unit, w.id, numbers).await;
        tx.commit().await.unwrap();
        plan
    };
    let plan = explain(repo::ai_audit::QUERIES[10], &[50]).await;
    assert!(
        plan.contains("ai_scoring_audit_logs_candidate_recent_idx"),
        "{plan}"
    );
    assert!(!plan.contains("\"Sort\""), "{plan}");
    assert!(plan.contains("\"Actual Rows\":50"), "{plan}");
    let mut tx = testing::tenant_tx(&w.app.pool, w.org.id).await;
    let high = repo::export_requests::high_water(&mut tx, w.org.unit, w.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let plan = explain(repo::export_requests::QUERIES[7], &[high - 3, high, 500]).await;
    assert!(
        plan.contains("ai_scoring_audit_logs_candidate_seq_idx"),
        "{plan}"
    );
    // The read starts at its key: it fetches the three rows after it and discards none.
    assert_eq!(
        plan.matches("\"Rows Removed by Filter\":0").count(),
        plan.matches("\"Rows Removed by Filter\"").count(),
        "{plan}"
    );
    assert!(plan.contains("\"Actual Rows\":3"), "{plan}");
    assert!(plan.contains("ai_audit_payloads_pkey"), "{plan}");
    assert!(!plan.contains("\"Sort\""), "{plan}");

    // The score entries of a previous address are asked for by page.
    let mut tx = testing::tenant_tx(&w.app.pool, w.org.id).await;
    let page = repo::export_requests::page(&mut tx, w.org.unit, w.id, 0, high, PAGE as i64)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let ids: Vec<String> = page
        .iter()
        .map(|(row, _)| format!("'{}'", row.id))
        .collect();
    let ids = format!("ARRAY[{}]::uuid[]", ids.join(","));
    let plan = explain(&testing::SCORE_ENTRIES.replace("$4", &ids), &[]).await;
    assert!(plan.contains("ai_audit_payloads_pkey"), "{plan}");
    assert!(!plan.contains("ai_audit_payloads_candidate_idx"), "{plan}");
}

fn omission(section: &str) -> Value {
    json!({ "section": section, "count": 1, "reason": "confirmed_under_previous_address" })
}

/// The parse whose document came under an address the candidate no longer holds is named by one
/// score entry of the second page.
#[tokio::test]
async fn a_score_of_a_previous_address_on_a_later_page_is_withheld_once() {
    let w = world(PAGE + 100).await;
    let (document, parse) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let (organization, unit, candidate) =
        (w.org.id.as_uuid(), w.org.unit.as_uuid(), w.id.as_uuid());
    w.sql(&format!(
        "INSERT INTO candidate_documents (id, organization_id, business_unit_id, candidate_id,
             kind, object_key, content_kind, size_bytes, sha256, created_at, channel,
             review_status, sender_key_digest)
         VALUES ('{document}', '{organization}', '{unit}', '{candidate}', 'resume',
             'org/{organization}/resumes/{document}', 'pdf', 10, repeat('a', 64),
             clock_timestamp(), 'inbound_email', 'accepted', sha256('former'))"
    ))
    .await;
    w.sql(&format!(
        "INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id,
             document_id, status, extractor, parser_version, source_text, source_text_sha256,
             parsed_profile_json, consent_grant_id, received_on, created_at, completed_at)
         SELECT '{parse}', '{organization}', '{unit}', '{candidate}', '{document}', 'succeeded',
             'pdf_text', 'rp1', 'text', sha256('text'), '{{}}'::jsonb, id, '2026-12-01',
             clock_timestamp(), clock_timestamp()
         FROM privacy_consents LIMIT 1"
    ))
    .await;
    w.sql(&format!(
        "UPDATE ai_audit_payloads SET outcome =
             jsonb_set(outcome::jsonb, '{{resume_parse_id}}', to_jsonb('{parse}'::text))::text
         WHERE entry_id = (SELECT id FROM ai_scoring_audit_logs ORDER BY chain_seq
             OFFSET {PAGE} + 10 LIMIT 1)"
    ))
    .await;

    let (document, _) = w.portal_download().await.finish().await;
    assert_eq!(
        document["ai_evaluations"].as_array().unwrap().len(),
        PAGE + 99
    );
    assert_eq!(
        document["omitted"],
        json!([
            omission("resume_parses"),
            omission("candidate_documents"),
            omission("ai_audit_entries"),
        ])
    );
}

#[tokio::test]
async fn a_withdrawal_commits_between_two_pages() {
    let w = world(PAGE + 1).await;
    let mut download = w.portal_download().await;
    download.next().await;
    assert_eq!(download.next().await, Some(Ok(PAGE)));
    w.consent(ConsentAction::Withdrawn).await;
    let (document, _) = download.finish().await;
    assert_eq!(
        document["ai_evaluations"].as_array().unwrap().len(),
        PAGE + 1
    );
}

#[derive(Debug, Clone, Copy)]
enum Ends {
    Erasure,
    PortalSignOut,
    StaffSignOut,
    PermissionRemoval,
}

/// Each of them, between two pages, stops the stream with no completion and no further audit.
#[tokio::test]
async fn losing_the_authority_between_pages_interrupts_the_download() {
    for ends in [
        Ends::Erasure,
        Ends::PortalSignOut,
        Ends::StaffSignOut,
        Ends::PermissionRemoval,
    ] {
        let w = world(PAGE + 1).await;
        let staff = matches!(ends, Ends::StaffSignOut | Ends::PermissionRemoval);
        let mut download = if staff {
            w.staff_download(None).await
        } else {
            w.portal_download().await
        };
        download.next().await;
        assert_eq!(download.next().await, Some(Ok(PAGE)), "{ends:?}");
        let ended = match ends {
            Ends::Erasure => w.erase().await,
            Ends::PortalSignOut => {
                portal_call(
                    &w.app.router,
                    "DELETE",
                    "/v1/portal/sessions/current",
                    &w.cookie,
                    None,
                )
                .await
            }
            Ends::StaffSignOut => {
                call(
                    &w.app.router,
                    "DELETE",
                    "/v1/auth/sessions/current",
                    &w.admin_token,
                    None,
                )
                .await
            }
            Ends::PermissionRemoval => {
                call(
                    &w.app.router,
                    "PATCH",
                    &format!("/v1/users/{}", w.admin),
                    &w.org.owner_token,
                    Some(json!({ "org_role": "member" })),
                )
                .await
            }
        };
        assert!(ended.status.is_success(), "{ends:?}: {}", ended.text);
        download.assert_interrupted().await;
        assert_eq!(w.audited("export.started").await, 1, "{ends:?}");
        assert_eq!(w.audited("export.generated").await, 0, "{ends:?}");
        assert!(
            w.requests()
                .await
                .iter()
                .all(|request| request["status"] != "completed"),
            "{ends:?}"
        );
    }
}

#[tokio::test]
async fn a_session_ended_before_the_first_page_leaves_only_the_first_sections() {
    let w = world(1).await;
    let mut download = w.portal_download().await;
    assert_eq!(download.next().await, Some(Ok(0)));
    let out = portal_call(
        &w.app.router,
        "DELETE",
        "/v1/portal/sessions/current",
        &w.cookie,
        None,
    )
    .await;
    assert!(out.status.is_success(), "{}", out.text);
    assert!(String::from_utf8_lossy(&download.received).contains("ana@example.com"));
    download.assert_interrupted().await;
    assert_eq!(w.audited("export.started").await, 1);
    assert_eq!(w.audited("export.generated").await, 0);
    assert_eq!(w.requests().await[0]["status"], "open");
}

/// Inside the window a completed request is delivered again, after it the routes that name it
/// refuse and the portal route starts a new one.
#[tokio::test]
async fn an_interrupted_portal_and_confirmed_export_each_complete_their_own_request_once() {
    let w = world(1).await;
    let confirmed = uuid::Uuid::new_v4().to_string();
    let now = w.app.clock.now();
    w.sql(&format!(
        "INSERT INTO privacy_requests
             (id, organization_id, business_unit_id, candidate_id, kind, status, requested_by,
              created_at, due_at)
         VALUES ('{confirmed}', '{}', '{}', '{}', 'export', 'awaiting_identity_check',
                 'candidate', '{now}', '{now}')",
        w.org.id, w.org.unit, w.id
    ))
    .await;
    // Both downloads stop before their end.
    w.portal_download().await.next().await;
    w.confirm_download(&confirmed).await.next().await;
    assert_eq!(w.requests().await.len(), 2);
    let due = |requests: &[Value]| {
        requests
            .iter()
            .find(|request| request["id"] == confirmed.as_str())
            .unwrap()["due_at"]
            .clone()
    };
    let due_before = due(&w.requests().await);

    w.portal_download().await.finish().await;
    let open = w
        .requests()
        .await
        .into_iter()
        .filter(|request| request["status"] == "open")
        .collect::<Vec<_>>();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0]["id"], confirmed.as_str());

    w.confirm_download(&confirmed).await.finish().await;
    let requests = w.requests().await;
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|r| r["status"] == "completed"));
    assert_eq!(due(&requests), due_before);
    assert_eq!(w.audited("export.generated").await, 2);
    assert_eq!(w.audited("export.redelivered").await, 0);

    w.portal_download().await.finish().await;
    w.confirm_download(&confirmed).await.finish().await;
    assert_eq!(w.requests().await.len(), 2);
    assert_eq!(w.audited("export.generated").await, 2);
    assert_eq!(w.audited("export.redelivered").await, 2);

    w.sql("UPDATE privacy_requests SET completed_at = completed_at - interval '25 hours'")
        .await;
    let late = portal_call(
        &w.app.router,
        "POST",
        &format!("/v1/portal/requests/{confirmed}/confirm"),
        &w.cookie,
        Some(json!({ "confirm": true })),
    )
    .await;
    assert_eq!(late.status, 409, "{}", late.text);
    w.portal_download().await.finish().await;
    assert_eq!(w.requests().await.len(), 3);
}

#[tokio::test]
async fn an_interrupted_staff_fulfilment_completes_the_recorded_request_once() {
    let w = world(1).await;
    let request = w.checked_export().await.to_string();
    let due = w.requests().await[0]["due_at"].clone();

    w.staff_download(Some(&request)).await.next().await;
    assert_eq!(w.audited("export.generated").await, 0);
    w.staff_download(Some(&request)).await.finish().await;
    let stored = w.requests().await;
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0]["status"], "completed");
    assert_eq!(stored[0]["due_at"], due);
    assert_eq!(w.audited("export.generated").await, 1);

    w.sql("UPDATE privacy_requests SET completed_at = completed_at - interval '25 hours'")
        .await;
    assert_eq!(w.staff_download(Some(&request)).await.status, 409);
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Boundary {
    Page,
    Finalization,
}

impl World {
    fn reference(&self) -> CandidateRef {
        CandidateRef {
            business_unit_id: self.org.unit,
            candidate_id: self.id,
            at: self.app.clock.now(),
        }
    }

    async fn begin_staff(&self) -> (Export, ExportAudience) {
        let audience = ExportAudience::Staff(self.admin_principal.clone());
        let keys = testing::digest_keys();
        let mut tx = testing::tenant_tx(&self.app.pool, self.org.id).await;
        let (export, _) = export::begin(
            &mut tx,
            &self.reference(),
            &self.caller(&audience),
            ExportFor::NewRequest,
            &ExportContext {
                keys: &keys,
                store: None,
                clock: self.app.clock.as_ref(),
                white_label_rpo: false,
                share_grant: None,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        (export, audience)
    }

    async fn begin_portal(&self) -> (Export, ExportAudience) {
        let audience = ExportAudience::Candidate(self.portal_principal.clone());
        let keys = testing::digest_keys();
        let mut tx = testing::tenant_tx(&self.app.pool, self.org.id).await;
        let (export, _) = export::begin(
            &mut tx,
            &self.reference(),
            &self.caller(&audience),
            ExportFor::NewRequest,
            &ExportContext {
                keys: &keys,
                store: None,
                clock: self.app.clock.as_ref(),
                white_label_rpo: false,
                share_grant: None,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        (export, audience)
    }

    fn caller<'a>(&self, audience: &'a ExportAudience) -> Caller<'a> {
        Caller {
            audience,
            actor: match audience {
                ExportAudience::Candidate(_) => Actor::Candidate(self.id),
                ExportAudience::Staff(_) => Actor::User(self.admin),
            },
            trace_id: None,
        }
    }

    /// One later transaction of an export, left open with its locks.
    async fn step(
        &self,
        boundary: Boundary,
        export: &Export,
        audience: &ExportAudience,
    ) -> (TenantTx, i32, Result<(), ExportError>) {
        let keys = testing::digest_keys();
        let context = ExportContext {
            keys: &keys,
            store: None,
            clock: self.app.clock.as_ref(),
            white_label_rpo: false,
            share_grant: None,
        };
        let mut tx = testing::tenant_tx(&self.app.pool, self.org.id).await;
        let pid = testing::backend_pid(&mut tx).await;
        repo::ai_audit::lock_candidate(&mut tx, self.org.unit, self.id)
            .await
            .unwrap();
        let result = match boundary {
            Boundary::Page => export::page(&mut tx, export, audience, 0, &context)
                .await
                .map(drop),
            Boundary::Finalization => {
                export::finish(&mut tx, export, &self.caller(audience), 0, &context)
                    .await
                    .map(drop)
            }
        };
        (tx, pid, result)
    }
}

#[derive(Debug, Clone, Copy)]
enum Writer {
    Erasure,
    SignOut,
    PermissionRemoval,
    Deactivation,
    PasswordReset,
}

const WRITERS: [Writer; 5] = [
    Writer::Erasure,
    Writer::SignOut,
    Writer::PermissionRemoval,
    Writer::Deactivation,
    Writer::PasswordReset,
];

impl World {
    /// The token of a password reset for the admin, to be confirmed later.
    async fn reset_token(&self) -> String {
        let response = public_post(
            &self.app,
            "/v1/auth/password-reset",
            json!({ "organization_slug": self.org.slug, "email": ADMIN_EMAIL }),
        )
        .await;
        assert_eq!(response.status, 202, "{}", response.text);
        self.app.background.idle().await;
        recorded_token(&self.mail, "/auth/reset-password")
    }

    /// The writer through its route.
    async fn write(&self, writer: Writer, token: &str) -> TestResponse {
        let owner = &self.org.owner_token;
        let router = &self.app.router;
        match writer {
            Writer::Erasure => self.erase().await,
            Writer::SignOut => {
                let path = "/v1/auth/sessions/current";
                call(router, "DELETE", path, &self.admin_token, None).await
            }
            Writer::PermissionRemoval => {
                let path = format!("/v1/users/{}", self.admin);
                let body = Some(json!({ "org_role": "member" }));
                call(router, "PATCH", &path, owner, body).await
            }
            Writer::Deactivation => {
                let path = format!("/v1/users/{}/deactivate", self.admin);
                call(router, "POST", &path, owner, None).await
            }
            Writer::PasswordReset => {
                public_post(
                    &self.app,
                    "/v1/auth/password-reset/confirm",
                    json!({ "token": token, "new_password": "a brand new password" }),
                )
                .await
            }
        }
    }

    /// The writer's locking statements, left uncommitted.
    async fn hold_write(&self, writer: Writer) -> (TenantTx, i32) {
        let now = self.app.clock.now();
        let mut tx = testing::tenant_tx(&self.app.pool, self.org.id).await;
        let pid = testing::backend_pid(&mut tx).await;
        match writer {
            Writer::Erasure => {
                Erasure::new(self.app.pool.clone(), testing::digest_keys())
                    .erase(
                        &mut tx,
                        &self.reference(),
                        Requester::Staff(self.org.owner),
                        None,
                    )
                    .await
                    .unwrap();
            }
            Writer::SignOut => {
                repo::sessions::revoke(&mut tx, self.admin_principal.session_id(), now)
                    .await
                    .unwrap();
            }
            Writer::PermissionRemoval => {
                let sql = format!(
                    "UPDATE users SET org_role = 'member' WHERE id = '{}'",
                    self.admin
                );
                testing::execute_plain(&mut tx, &sql).await;
            }
            Writer::Deactivation | Writer::PasswordReset => {
                // The user's row first, then their sessions, as both routes write them.
                let sql = if matches!(writer, Writer::Deactivation) {
                    format!(
                        "UPDATE users SET status = 'deactivated' WHERE id = '{}'",
                        self.admin
                    )
                } else {
                    format!(
                        "UPDATE users SET password_hash = 'replaced' WHERE id = '{}'",
                        self.admin
                    )
                };
                testing::execute_plain(&mut tx, &sql).await;
                repo::sessions::revoke_for_user(&mut tx, self.admin, None, now)
                    .await
                    .unwrap();
            }
        }
        (tx, pid)
    }
}

/// The writer waits for the export's transaction, commits after it, and the next one fails.
#[tokio::test]
async fn a_writer_waits_for_a_page_and_for_the_finalization() {
    for boundary in [Boundary::Page, Boundary::Finalization] {
        for writer in WRITERS {
            let w = world(1).await;
            let token = match writer {
                Writer::PasswordReset => w.reset_token().await,
                _ => String::new(),
            };
            let (export, audience) = w.begin_staff().await;
            let (tx, pid, result) = w.step(boundary, &export, &audience).await;
            result.unwrap();
            let mut write = std::pin::pin!(w.write(writer, &token));
            tokio::select! {
                done = &mut write => panic!("{writer:?} did not wait at {boundary:?}: {}", done.status),
                () = testing::until_someone_waits_on(&w.app.pool, pid) => {}
            }
            tx.commit().await.unwrap();
            let done = write.await;
            assert!(done.status.is_success(), "{writer:?}: {}", done.text);
            let (tx, _, after) = w.step(boundary, &export, &audience).await;
            drop(tx);
            assert_refused(writer, after);
        }
    }
}

/// The export's transaction waits for an uncommitted writer and then reads nothing.
#[tokio::test]
async fn a_page_and_the_finalization_wait_for_a_writer_and_then_fail() {
    for boundary in [Boundary::Page, Boundary::Finalization] {
        for writer in WRITERS {
            let w = world(1).await;
            let (export, audience) = w.begin_staff().await;
            let (held, pid) = w.hold_write(writer).await;
            let mut step = std::pin::pin!(w.step(boundary, &export, &audience));
            tokio::select! {
                _ = &mut step => panic!("{boundary:?} did not wait for {writer:?}"),
                () = testing::until_someone_waits_on(&w.app.pool, pid) => {}
            }
            held.commit().await.unwrap();
            let (tx, _, result) = step.await;
            drop(tx);
            assert_refused(writer, result);
            assert_eq!(w.audited("export.generated").await, 0);
        }
    }
}

fn assert_refused(writer: Writer, result: Result<(), ExportError>) {
    let refused = match writer {
        Writer::Erasure => matches!(result, Err(ExportError::Privacy(PrivacyError::Anonymized))),
        Writer::SignOut | Writer::Deactivation | Writer::PasswordReset => {
            matches!(result, Err(ExportError::SessionEnded))
        }
        Writer::PermissionRemoval => matches!(result, Err(ExportError::Forbidden)),
    };
    assert!(refused, "{writer:?}: {result:?}");
}

#[tokio::test]
async fn a_page_of_another_unit_finds_nothing() {
    let w = world(2).await;
    let other = testing::create_business_unit(&w.app.pool, w.org.id, "Berlin").await;
    let mut tx = testing::tenant_tx(&w.app.pool, w.org.id).await;
    let rows = repo::export_requests::page(&mut tx, other, w.id, 0, i64::MAX, 500)
        .await
        .unwrap();
    assert!(rows.is_empty());
    tx.commit().await.unwrap();
}

/// REL-01: every query of the export's repository ran here, under a tenant transaction.
#[tokio::test]
async fn every_query_of_a_streamed_export_is_tenant_scoped() {
    let w = world(1).await;
    w.portal_download().await.finish().await;
    w.portal_download().await.finish().await;
    w.staff_download(None).await.finish().await;
    // A named request: the portal's own is not one staff can export.
    let named = w.requests().await;
    let portal = named
        .iter()
        .find(|r| r["requested_by"] == "candidate")
        .unwrap();
    let refused = w.staff_download(portal["id"].as_str()).await;
    assert_eq!(refused.status, 409);
    let ran = testing::recorded_queries();
    for query in repo::export_requests::QUERIES {
        assert!(ran.contains(query), "not exercised:\n{query}");
        assert!(query.contains("organization_id = $1"), "{query}");
    }
}

/// A client that stops reading holds no share of the portal's capacity.
#[tokio::test]
async fn paused_downloads_leave_the_portal_open() {
    let w = world(1).await;
    let capacity = (w.app.pool.options().get_max_connections() as usize / 2).max(1);
    let mut paused = Vec::new();
    for _ in 0..=capacity {
        paused.push(w.portal_download().await);
    }
    let me = portal_call(&w.app.router, "GET", "/v1/portal/me", &w.cookie, None).await;
    assert_eq!(me.status, 200, "{}", me.text);
    for download in paused {
        download.finish().await;
    }
}

/// A portal sign-out and a portal export wait for each other at a page and at the finalization.
#[tokio::test]
async fn a_portal_sign_out_and_a_portal_export_wait_for_each_other() {
    for boundary in [Boundary::Page, Boundary::Finalization] {
        let w = world(1).await;
        let (export, audience) = w.begin_portal().await;
        let (tx, pid, result) = w.step(boundary, &export, &audience).await;
        result.unwrap();
        let mut sign_out = std::pin::pin!(ats_core::portal::sessions::end(
            &w.app.pool,
            &w.portal_principal
        ));
        tokio::select! {
            _ = &mut sign_out => panic!("the sign-out did not wait at {boundary:?}"),
            () = testing::until_someone_waits_on(&w.app.pool, pid) => {}
        }
        tx.commit().await.unwrap();
        assert!(sign_out.await.unwrap());

        let w = world(1).await;
        let (export, audience) = w.begin_portal().await;
        let mut held = testing::tenant_tx(&w.app.pool, w.org.id).await;
        let pid = testing::backend_pid(&mut held).await;
        let ended = repo::portal::delete_session(
            &mut held,
            w.org.unit,
            w.id,
            w.portal_principal.session_id,
        )
        .await
        .unwrap();
        assert!(ended);
        let mut step = std::pin::pin!(w.step(boundary, &export, &audience));
        tokio::select! {
            _ = &mut step => panic!("{boundary:?} did not wait for the sign-out"),
            () = testing::until_someone_waits_on(&w.app.pool, pid) => {}
        }
        held.commit().await.unwrap();
        let (tx, _, result) = step.await;
        drop(tx);
        assert!(
            matches!(result, Err(ExportError::SessionEnded)),
            "{result:?}"
        );
        assert_eq!(w.audited("export.generated").await, 0);
    }
}

impl World {
    /// A second portal session of the same candidate.
    async fn other_session(&self) -> String {
        let (_, token) = insert_portal_session(
            &self.app.pool,
            self.org.id,
            self.org.unit,
            self.id,
            "second-session@example.com",
            self.app.clock.now(),
        )
        .await;
        token.cookie_value().to_owned()
    }

    async fn confirm(&self, cookie: &str, request: &str) -> TestResponse {
        portal_call(
            &self.app.router,
            "POST",
            &format!("/v1/portal/requests/{request}/confirm"),
            cookie,
            Some(json!({ "confirm": true })),
        )
        .await
    }

    async fn export_waiting_for_confirmation(&self) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        let now = self.app.clock.now();
        self.sql(&format!(
            "INSERT INTO privacy_requests
                 (id, organization_id, business_unit_id, candidate_id, kind, status,
                  requested_by, created_at, due_at)
             VALUES ('{id}', '{}', '{}', '{}', 'export', 'awaiting_identity_check',
                     'candidate', '{now}', '{now}')",
            self.org.id, self.org.unit, self.id
        ))
        .await;
        id
    }

    /// Files an export in a new phone session.
    async fn file_by_phone(&self) -> TestResponse {
        let (session, token) = testing::insert_phone_portal_session(
            &self.app.pool,
            self.org.id,
            self.org.unit,
            self.id,
            "phone-session@example.com",
            self.app.clock.now(),
        )
        .await;
        self.sql(&format!(
            "UPDATE portal_sessions SET proof_method = 'phone_code', proof_issue_seq = 1
             WHERE id = '{session}'"
        ))
        .await;
        portal_call(
            &self.app.router,
            "POST",
            "/v1/portal/requests",
            token.cookie_value(),
            Some(json!({ "kind": "export", "session_reference": session.to_string() })),
        )
        .await
    }

    /// The export requests of the register, and of the adherence report.
    async fn reported(&self) -> (usize, u64) {
        let window = reports::Window {
            from: "2000-01-01T00:00:00Z".parse().unwrap(),
            to: "2100-01-01T00:00:00Z".parse().unwrap(),
            unit: None,
        };
        let mut tx = testing::tenant_tx(&self.app.pool, self.org.id).await;
        let register: Vec<_> = reports::request_register(window)
            .fetch(&mut tx)
            .try_collect()
            .await
            .unwrap();
        let adherence: Vec<_> = reports::request_adherence(window, self.app.clock.now())
            .fetch(&mut tx)
            .try_collect()
            .await
            .unwrap();
        tx.commit().await.unwrap();
        (
            register.iter().filter(|row| row.kind == "export").count(),
            adherence
                .iter()
                .filter(|row| row.kind == "export")
                .map(|row| row.total)
                .sum(),
        )
    }

    /// The export requests the Talent & Privacy dashboard counts as opened and as open.
    async fn dashboard_exports(&self) -> (i64, i64) {
        let response = call(
            &self.app.router,
            "GET",
            "/v1/analytics/dashboards/talent_privacy",
            &self.org.owner_token,
            None,
        )
        .await;
        assert_eq!(response.status, 200, "{}", response.text);
        let body = response.json();
        let row = body["widgets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|widget| widget["key"] == "privacy_requests")
            .unwrap_or_else(|| panic!("{body}"))["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["key"] == "export")
            .unwrap()
            .clone();
        let count = |key: &str| row["values"][key].as_i64().unwrap();
        (count("opened"), count("open"))
    }
}

#[tokio::test]
async fn a_second_session_never_reaches_the_first_sessions_export() {
    let w = world(1).await;
    let confirmed = w.export_waiting_for_confirmation().await;
    w.portal_download().await.next().await;
    w.confirm_download(&confirmed).await.next().await;
    let other = w.other_session().await;
    let download = || portal_request("GET", "/v1/portal/export", Some(&other), None, PEER);

    w.open(download()).await.finish().await;
    assert_eq!(w.requests().await.len(), 3);
    let refused = w.confirm(&other, &confirmed).await;
    assert_eq!(refused.status, 409, "{}", refused.text);

    w.portal_download().await.finish().await;
    w.confirm_download(&confirmed).await.finish().await;
    let third = w.other_session().await;
    let third_download = portal_request("GET", "/v1/portal/export", Some(&third), None, PEER);
    w.open(third_download).await.finish().await;
    assert_eq!(w.requests().await.len(), 4);
    let refused = w.confirm(&third, &confirmed).await;
    assert_eq!(refused.status, 409, "{}", refused.text);
    assert_eq!(w.audited("export.redelivered").await, 0);
}

#[tokio::test]
async fn a_staff_attempt_leaves_the_confirmed_export_to_its_candidates_session() {
    let w = world(1).await;
    let confirmed = w.export_waiting_for_confirmation().await;
    w.confirm_download(&confirmed).await.next().await;
    w.staff_download(Some(&confirmed)).await.next().await;

    let other = w.other_session().await;
    let refused = w.confirm(&other, &confirmed).await;
    assert_eq!(refused.status, 409, "{}", refused.text);

    w.confirm_download(&confirmed).await.finish().await;
    let requests = w.requests().await;
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["status"], "completed");
    assert_eq!(w.audited("export.generated").await, 1);
}

#[tokio::test]
async fn an_export_staff_completed_is_redelivered_to_staff_and_not_to_the_candidate() {
    let w = world(1).await;
    let confirmed = w.export_waiting_for_confirmation().await;
    w.confirm_download(&confirmed).await.next().await;
    w.staff_download(Some(&confirmed)).await.finish().await;

    let refused = w.confirm(&w.cookie, &confirmed).await;
    assert_eq!(refused.status, 409, "{}", refused.text);
    let again = w.staff_download(Some(&confirmed)).await;
    assert_eq!(again.status, 200);
    again.finish().await;
    assert_eq!(w.audited("export.generated").await, 1);
    assert_eq!(w.audited("export.redelivered").await, 1);
}

#[tokio::test]
async fn an_unfinished_portal_download_is_in_no_list_or_report_and_swallows_no_filing() {
    let w = world(1).await;
    w.portal_download().await.next().await;
    assert_eq!(w.reported().await, (0, 0));
    let me = portal_call(&w.app.router, "GET", "/v1/portal/me", &w.cookie, None).await;
    assert_eq!(me.json()["requests"], json!([]));
    assert_eq!(w.dashboard_exports().await, (0, 0));

    let filed = w.file_by_phone().await;
    assert_eq!(filed.status, 201, "{}", filed.text);
    assert_eq!(filed.json()["status"], "awaiting_identity_check");

    w.portal_download().await.finish().await;
    assert_eq!(w.reported().await, (2, 2));
}

#[tokio::test]
async fn a_phone_filing_does_not_reuse_an_unfinished_staff_export() {
    let w = world(1).await;
    w.staff_download(None).await.next().await;
    let filed = w.file_by_phone().await;
    assert_eq!(filed.status, 201, "{}", filed.text);
    assert_eq!(filed.json()["status"], "awaiting_identity_check");

    // One that staff recorded waits for the organization, so it answers the next filing.
    w.sql("DELETE FROM privacy_requests WHERE status = 'awaiting_identity_check'")
        .await;
    w.sql("UPDATE privacy_requests SET received_via = 'letter'")
        .await;
    let again = w.file_by_phone().await;
    assert_eq!(again.status, 200, "{}", again.text);
    assert_eq!(again.json()["status"], "open");
}

#[tokio::test]
async fn an_export_is_completed_and_audited_at_the_time_it_ends() {
    let w = world(1).await;
    for action in ["export.generated", "export.redelivered"] {
        let mut download = w.portal_download().await;
        download.next().await;
        w.app.clock.advance(std::time::Duration::from_secs(600));
        let ended = w.app.clock.now();
        download.finish().await;
        let stored = &w.requests().await[0];
        if action == "export.generated" {
            let completed: jiff::Timestamp =
                stored["completed_at"].as_str().unwrap().parse().unwrap();
            assert_eq!(completed.as_microsecond(), ended.as_microsecond());
        }
        let audited = testing::snapshot(&w.app.pool, "audit_logs")
            .await
            .iter()
            .map(|row| serde_json::from_str::<Value>(row).unwrap())
            .find(|row| row["action"] == action)
            .unwrap();
        let at: jiff::Timestamp = audited["occurred_at"].as_str().unwrap().parse().unwrap();
        assert_eq!(at.as_microsecond(), ended.as_microsecond(), "{action}");
    }
}

impl World {
    async fn checked_export(&self) -> uuid::Uuid {
        let w = self;
        let mut tx = testing::tenant_tx(&w.app.pool, w.org.id).await;
        let revision = repo::candidates::get(&mut tx, w.org.unit, w.id)
            .await
            .unwrap()
            .unwrap()
            .phone_revision;
        tx.commit().await.unwrap();
        let recorded = call(
            &w.app.router,
            "POST",
            &format!(
                "/v1/business-units/{}/candidates/{}/privacy-requests",
                w.org.unit, w.id
            ),
            &w.admin_token,
            Some(json!({
                "kind": "export",
                "received_via": "letter",
                "received_on": w.app.clock.now().to_string()[..10],
                "identity_checked": true,
                "phone_checked": true,
                "phone_revision": revision,
            })),
        )
        .await;
        assert_eq!(recorded.status, 201, "{}", recorded.text);
        serde_json::from_value(recorded.json()["id"].clone()).unwrap()
    }

    async fn audio(&self) -> uuid::Uuid {
        self.audio_in(None).await
    }

    async fn audio_in(&self, store: Option<&dyn ats_core::storage::ObjectStore>) -> uuid::Uuid {
        let pool = &self.app.pool;
        let application = testing::pipeline::insert_application(
            pool,
            self.org.id,
            self.org.unit,
            self.id,
            self.admin,
            self.app.clock.now(),
        )
        .await;
        let session = if store.is_some() {
            let account = uuid::Uuid::new_v4();
            let session = uuid::Uuid::new_v4();
            self.sql(&format!("INSERT INTO messaging_channel_accounts
                (id, organization_id, kind, adapter, display_name, sender_id, provider_account_id,
                 access_secret, webhook_secret, webhook_secret_digest, verify_token, created_at, updated_at)
                VALUES ('{account}', '{}', 'whatsapp', 'whatsapp_cloud', 'WhatsApp', '100', '200',
                 decode(repeat('12', 40), 'hex'), decode(repeat('12', 40), 'hex'),
                 decode(repeat('ab', 32), 'hex'), decode(repeat('12', 40), 'hex'), now(), now())
                 ON CONFLICT DO NOTHING", self.org.id)).await;
            self.sql(&format!("INSERT INTO messaging_sessions
                (id, organization_id, business_unit_id, job_id, application_id, candidate_id,
                channel, locale, status, ai_review, questions_snapshot, notice_snapshot,
                started_by, started_at, ended_at, account_id, recipient_address, contact_permission)
                SELECT '{session}', organization_id, '{}', '{}', '{}', '{}', 'whatsapp', 'en-US',
                'completed', 'declined', '[]', '[]', jsonb_build_object('kind','user','id','{}'::uuid),
                now(), now(), id, '{PHONE}', '{{}}'
                FROM messaging_channel_accounts WHERE organization_id = '{}' AND kind = 'whatsapp'",
                self.org.unit, application.job_id, application.application_id, self.id, self.admin, self.org.id)).await;
            session
        } else {
            common::world::screening_session(
                pool,
                self.org.id,
                self.org.unit,
                &application,
                self.admin,
            )
            .await
            .0
        };
        common::insert_audio_answer(pool, self.org.id, session, store)
            .await
            .0
    }

    async fn handover(&self, request: uuid::Uuid) -> Vec<uuid::Uuid> {
        let mut tx = testing::tenant_tx(&self.app.pool, self.org.id).await;
        let ids = export::handover_audio(
            &mut tx,
            self.org.unit,
            self.id,
            request,
            Some(self.app.clock.now()),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        ids
    }
}

fn listed_audio(document: &Value) -> Vec<uuid::Uuid> {
    document["screenings"].as_array().unwrap().iter()
        .filter_map(|session| session["messages"].as_array())
        .flatten()
        .filter(|message| !message["audio"].is_null())
        .map(|message| {
            let bytes = ats_core::ai::ogg::opus_fixture(3, &[]);
            use sha2::{Digest, Sha256};
            assert_eq!(message["audio"], json!({
                "seconds": 3, "bytes": bytes.len(), "sha256": hex::encode(Sha256::digest(&bytes)),
                "link": null,
            }));
            serde_json::from_value(message["id"].clone()).unwrap()
        }).collect()
}

#[tokio::test]
async fn staff_audio_membership_belongs_to_the_first_stream_to_finish() {
    let w = world(0).await;
    let request = w.checked_export().await;
    let first = w.audio().await;
    let abandoned = w.audio().await;
    let mut interrupted = w.staff_download(Some(&request.to_string())).await;
    assert_eq!(interrupted.next().await, Some(Ok(0)));
    drop(interrupted);
    assert!(w.handover(request).await.is_empty());
    assert_eq!(
        testing::snapshot(&w.app.pool, "screening_audio_exports")
            .await
            .len(),
        0
    );

    let mut earlier = w.staff_download(Some(&request.to_string())).await;
    assert_eq!(earlier.next().await, Some(Ok(0)));
    w.sql(&format!(
        "UPDATE messaging_sessions SET recipient_unverified_at = now()
        WHERE id = (SELECT session_id FROM messaging_messages WHERE id = '{abandoned}')"
    ))
    .await;
    let second = w.audio().await;
    let late = w.audio().await;
    w.sql(&format!(
        "UPDATE messaging_messages SET media_upload_state = 'pending',
        media_upload_start_by = now() WHERE id = '{late}'"
    ))
    .await;
    let mut winner = w.staff_download(Some(&request.to_string())).await;
    assert_eq!(winner.next().await, Some(Ok(0)));
    w.sql(&format!(
        "UPDATE messaging_messages SET media_upload_state = 'confirmed',
        media_upload_start_by = NULL WHERE id = '{late}'"
    ))
    .await;
    let (document, _) = winner.finish().await;
    let mut expected = vec![first, second];
    expected.sort();
    let mut listed = listed_audio(&document);
    listed.sort();
    assert_eq!(listed, expected);
    assert_eq!(w.handover(request).await, expected);

    w.sql("UPDATE messaging_sessions SET recipient_unverified_at = NULL")
        .await;
    let mut earlier_ids = listed_audio(&earlier.finish().await.0);
    earlier_ids.sort();
    let mut earlier_expected = vec![first, abandoned];
    earlier_expected.sort();
    assert_eq!(earlier_ids, earlier_expected);
    assert_eq!(w.handover(request).await, expected);
    let (repeat, _) = w
        .staff_download(Some(&request.to_string()))
        .await
        .finish()
        .await;
    let mut repeated = listed_audio(&repeat);
    repeated.sort();
    assert_eq!(repeated, expected);
    assert_eq!(w.handover(request).await, expected);
    w.sql(&format!(
        "UPDATE messaging_sessions SET recipient_unverified_at = now()
        WHERE id = (SELECT session_id FROM messaging_messages WHERE id = '{first}')"
    ))
    .await;
    assert_eq!(w.handover(request).await, [second]);
    let (repeat, _) = w
        .staff_download(Some(&request.to_string()))
        .await
        .finish()
        .await;
    assert_eq!(listed_audio(&repeat), [second]);
    assert_eq!(w.audited("export.generated").await, 1);
}

#[tokio::test]
async fn staff_audio_membership_fails_closed_for_legacy_requests_and_erasure() {
    let w = world(0).await;
    let message = w.audio().await;
    let legacy = w.checked_export().await;
    w.staff_download(Some(&legacy.to_string()))
        .await
        .finish()
        .await;
    assert_eq!(w.handover(legacy).await, [message]);
    w.sql("DELETE FROM screening_audio_exports").await;
    assert!(w.handover(legacy).await.is_empty());
    let (repeat, _) = w
        .staff_download(Some(&legacy.to_string()))
        .await
        .finish()
        .await;
    assert!(listed_audio(&repeat).is_empty());

    let request = w.checked_export().await;
    w.staff_download(Some(&request.to_string()))
        .await
        .finish()
        .await;
    assert_eq!(w.handover(request).await, [message]);
    assert!(w.handover(legacy).await.is_empty());
    assert_eq!(w.erase().await.status, 200);
    assert!(w.handover(request).await.is_empty());
    assert!(
        testing::snapshot(&w.app.pool, "screening_audio_exports")
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn staff_audio_membership_requires_the_original_proof_and_current_recording() {
    let w = world(0).await;
    let message = w.audio().await;
    let (document, _) = w.staff_download(None).await.finish().await;
    assert_eq!(listed_audio(&document), [message]);
    let unchecked = serde_json::from_value(w.requests().await[0]["id"].clone()).unwrap();
    assert!(w.handover(unchecked).await.is_empty());

    let request = w.checked_export().await;
    w.staff_download(Some(&request.to_string()))
        .await
        .finish()
        .await;
    assert_eq!(w.handover(request).await, [message]);
    let completed: jiff::Timestamp = w
        .requests()
        .await
        .into_iter()
        .find(|row| row["id"] == json!(request))
        .unwrap()["completed_at"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let cutoff = completed
        .checked_add(jiff::SignedDuration::from_hours(7 * 24))
        .unwrap();
    let mut tx = testing::tenant_tx(&w.app.pool, w.org.id).await;
    assert!(
        export::handover_audio(&mut tx, w.org.unit, w.id, request, Some(cutoff))
            .await
            .unwrap()
            .is_empty()
    );
    tx.commit().await.unwrap();

    w.sql(
        "UPDATE messaging_messages SET media_upload_state = NULL, media_object_key = NULL,
        media_seconds = NULL, media_bytes = NULL, media_sha256 = NULL WHERE content_kind = 'audio'",
    )
    .await;
    assert!(w.handover(request).await.is_empty());
    let (repeat, _) = w
        .staff_download(Some(&request.to_string()))
        .await
        .finish()
        .await;
    assert!(listed_audio(&repeat).is_empty());
}

#[test]
fn staff_audio_membership_is_isolated_by_tenant_unit_candidate_and_request() {
    use proptest::prelude::*;
    use proptest::test_runner::{Config, TestRunner};

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let w = runtime.block_on(world(0));
    let (request, message, other, unit, candidate) = runtime.block_on(async {
        let request = w.checked_export().await;
        let message = w.audio().await;
        w.staff_download(Some(&request.to_string()))
            .await
            .finish()
            .await;
        let other = org(&w.app, "other-streams").await;
        let unit = testing::create_business_unit(&w.app.pool, w.org.id, "Berlin").await;
        let candidate = testing::insert_candidate(
            &w.app.pool,
            w.org.id,
            w.org.unit,
            w.admin,
            "Other",
            "other@example.test",
            w.app.clock.now(),
        )
        .await;
        (request, message, other, unit, candidate)
    });
    let mut runner = TestRunner::new(Config {
        cases: 32,
        failure_persistence: None,
        ..Config::default()
    });
    runner.run(&(any::<bool>(), any::<bool>(), any::<bool>(), any::<bool>()),
        |(same_org, same_unit, same_candidate, same_request)| {
            let org = if same_org { w.org.id } else { other.id };
            let unit = if same_unit { w.org.unit } else { unit };
            let candidate = if same_candidate { w.id } else { candidate };
            let target = if same_request { request } else { uuid::Uuid::new_v4() };
            runtime.block_on(async {
                let mut tx = testing::tenant_tx(&w.app.pool, org).await;
                let ids = export::handover_audio(&mut tx, unit, candidate, target, Some(w.app.clock.now())).await.unwrap();
                if same_org && same_unit && same_candidate && same_request {
                    prop_assert_eq!(ids, [message]);
                } else {
                    prop_assert!(ids.is_empty());
                }
                if !same_org {
                    prop_assert_eq!(testing::count_rows(&mut tx, "screening_audio_exports").await, 0);
                    prop_assert_eq!(testing::try_execute(&mut tx,
                        "DELETE FROM screening_audio_exports WHERE request_id = $1 AND message_id = $2",
                        request, message).await.unwrap(), 0);
                }
                tx.commit().await.unwrap();
                prop_assert_eq!(w.handover(request).await, [message]);
                Ok(())
            })
        }).unwrap();
}

async fn audio_world(s3: bool) -> (World, ats_core::storage::ConfiguredStore, tempfile::TempDir) {
    use ats_core::storage::{
        ConfiguredStore, DEFAULT_MAX_OBJECT_BYTES, LocalFsObjectStore, S3ObjectStore,
    };
    let mut w = world(0).await;
    let root = tempfile::tempdir().unwrap();
    let clock = Arc::new(ats_core::ai::SystemClock);
    let store = if s3 {
        let prefix = testing::s3::S3TestPrefix::new();
        ConfiguredStore::S3(Arc::new(
            S3ObjectStore::new(prefix.settings(), DEFAULT_MAX_OBJECT_BYTES, clock).unwrap(),
        ))
    } else {
        ConfiguredStore::Local(Arc::new(LocalFsObjectStore::new(
            root.path().to_owned(),
            vec![1; 32].into(),
            DEFAULT_MAX_OBJECT_BYTES,
            clock,
        )))
    };
    w.app.configure_scheduling(|mut state| {
        state.screening = Some(common::screening_config());
        state.with_storage(store.clone())
    });
    (w, store, root)
}

impl World {
    async fn checked_phone_request(&self, checked: bool) -> uuid::Uuid {
        let filed = self.file_by_phone().await;
        assert_eq!(filed.status, 201, "{}", filed.text);
        let id = filed.json()["id"].as_str().unwrap().to_owned();
        let mut statement = json!({"identity_checked": true});
        if checked {
            let mut tx = testing::tenant_tx(&self.app.pool, self.org.id).await;
            let revision = repo::candidates::get(&mut tx, self.org.unit, self.id)
                .await
                .unwrap()
                .unwrap()
                .phone_revision;
            tx.commit().await.unwrap();
            statement["phone_checked"] = json!(true);
            statement["phone_revision"] = json!(revision);
        }
        let released = call(
            &self.app.router,
            "POST",
            &format!(
                "/v1/business-units/{}/privacy-requests/{id}/identity-check",
                self.org.unit
            ),
            &self.admin_token,
            Some(statement),
        )
        .await;
        assert_eq!(released.status, 200, "{}", released.text);
        id.parse().unwrap()
    }

    async fn clear_audio(&self, store: &dyn ats_core::storage::ObjectStore) {
        for row in testing::snapshot(&self.app.pool, "messaging_messages").await {
            let row: Value = serde_json::from_str(&row).unwrap();
            if let Some(key) = row["media_object_key"].as_str() {
                store
                    .delete_permanently(&ats_core::storage::ObjectKey::parse_stored(key).unwrap())
                    .await
                    .unwrap();
            }
        }
    }
}

#[tokio::test]
async fn handover_routes_release_only_the_checked_exports_recordings() {
    for s3 in [false, true] {
        for phone in [false, true] {
            handover_routes(s3, phone).await;
        }
    }
}

async fn handover_routes(s3: bool, phone: bool) {
    let (w, configured, _root) = audio_world(s3).await;
    let store = configured.store();
    let candidate = format!("/v1/business-units/{}/candidates/{}", w.org.unit, w.id);
    if phone {
        let changed = call(
            &w.app.router,
            "PATCH",
            &candidate,
            &w.org.owner_token,
            Some(json!({"email":null})),
        )
        .await;
        assert_eq!(changed.status, 200, "{}", changed.text);
        assert!(changed.json()["email"].is_null());
    }
    let message = w.audio_in(Some(store.as_ref())).await;
    let second = w.audio_in(Some(store.as_ref())).await;
    let request = if phone {
        w.checked_phone_request(true).await
    } else {
        w.checked_export().await
    };
    w.staff_download(Some(&request.to_string()))
        .await
        .finish()
        .await;
    let unchecked = if phone {
        let id = w.checked_phone_request(false).await;
        w.staff_download(Some(&id.to_string())).await.finish().await;
        id
    } else {
        w.staff_download(None).await.finish().await;
        serde_json::from_value(
            w.requests()
                .await
                .into_iter()
                .find(|row| row["id"] != request.to_string())
                .unwrap()["id"]
                .clone(),
        )
        .unwrap()
    };
    w.sql(
        "UPDATE privacy_requests SET completed_at = clock_timestamp() WHERE status = 'completed'",
    )
    .await;
    w.sql(&format!("UPDATE privacy_requests SET completed_at = clock_timestamp() - interval '7 days' + interval '1 second' WHERE id = '{request}'")).await;
    let later = w.audio_in(Some(store.as_ref())).await;
    let path = format!(
        "/v1/business-units/{}/privacy-requests/{request}/screening-audio",
        w.org.unit
    );
    let other = path.replace(&request.to_string(), &unchecked.to_string());
    assert_eq!(
        call(&w.app.router, "GET", &other, &w.admin_token, None)
            .await
            .json()["items"],
        json!([])
    );
    let missing = call(
        &w.app.router,
        "GET",
        &format!("{other}/{message}"),
        &w.admin_token,
        None,
    )
    .await;
    assert_eq!(missing.status, 404);
    let list = call(&w.app.router, "GET", &path, &w.admin_token, None).await;
    assert_eq!(list.status, 200, "{}", list.text);
    let items = list.json()["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 2);
    assert_ne!(items[0]["session_id"], items[1]["session_id"]);
    for message in [message, second] {
        assert!(
            items
                .iter()
                .any(|item| item["message_id"] == message.to_string())
        );
        let response = w
            .app
            .router
            .clone()
            .oneshot(session_request(
                "GET",
                &format!("{path}/{message}"),
                Some(&w.admin_token),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert_eq!(response.headers()["content-disposition"], "attachment");
        assert_eq!(
            response
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .as_ref(),
            ats_core::ai::ogg::opus_fixture(3, &[])
        );
    }
    let audits: Vec<Value> = testing::snapshot(&w.app.pool, "audit_logs")
        .await
        .iter()
        .map(|row| serde_json::from_str::<Value>(row).unwrap())
        .filter(|row| row["action"] == "screening.audio_accessed")
        .collect();
    assert_eq!(audits.len(), 2);
    for id in [message, second] {
        assert_eq!(
            audits
                .iter()
                .filter(|row| row["details"] == json!({"request_id":request,"message_id":id}))
                .count(),
            1
        );
    }
    let refused = call(
        &w.app.router,
        "GET",
        &format!("{path}/{later}"),
        &w.admin_token,
        None,
    )
    .await;
    assert_eq!(refused.status, 404);
    w.sql(&format!("UPDATE privacy_requests SET completed_at = clock_timestamp() - interval '7 days' WHERE id = '{request}'")).await;
    assert_eq!(
        call(&w.app.router, "GET", &path, &w.admin_token, None)
            .await
            .json()["items"],
        json!([])
    );
    let expired = call(
        &w.app.router,
        "GET",
        &format!("{path}/{message}"),
        &w.admin_token,
        None,
    )
    .await;
    assert_eq!(expired.status, 404);
    for response in [refused, expired] {
        let mut body = response.json();
        body.as_object_mut().unwrap().remove("trace_id");
        let mut expected = missing.json();
        expected.as_object_mut().unwrap().remove("trace_id");
        assert_eq!(body, expected);
    }
    let stale = if phone {
        w.checked_phone_request(true).await
    } else {
        w.checked_export().await
    };
    let corrected = call(
        &w.app.router,
        "PATCH",
        &candidate,
        &w.org.owner_token,
        Some(json!({"phone":"+14155550111"})),
    )
    .await;
    assert_eq!(corrected.status, 200, "{}", corrected.text);
    w.staff_download(Some(&stale.to_string()))
        .await
        .finish()
        .await;
    let stale_request = w
        .requests()
        .await
        .into_iter()
        .find(|row| row["id"] == stale.to_string())
        .unwrap();
    assert!(stale_request["proof_kind"].is_null());
    assert!(stale_request["proof_phone_revision"].is_null());
    let stale_path = path.replace(&request.to_string(), &stale.to_string());
    assert_eq!(
        call(&w.app.router, "GET", &stale_path, &w.admin_token, None)
            .await
            .json()["items"],
        json!([])
    );
    for id in [message, second] {
        assert_eq!(
            call(
                &w.app.router,
                "GET",
                &format!("{stale_path}/{id}"),
                &w.admin_token,
                None
            )
            .await
            .status,
            404
        );
    }
    assert_eq!(w.audited("screening.audio_accessed").await, 2);
    w.clear_audio(store.as_ref()).await;
}

fn refusal(response: TestResponse) -> Value {
    assert_eq!(response.status, 404, "{}", response.text);
    assert!(!response.headers.contains_key("location"));
    assert!(!response.text.contains("/v1/files/"));
    assert!(!response.text.contains("screening/"));
    let mut body = response.json();
    body.as_object_mut().unwrap().remove("trace_id");
    assert_eq!(body["instance"], "/v1/screening-audio");
    body
}

#[tokio::test]
async fn audio_refusals_are_identical_across_routes_before_storage_cleanup() {
    for s3 in [false, true] {
        for scheduled in [false, true] {
            let (w, configured, _root) = audio_world(s3).await;
            let store = configured.store();
            if scheduled {
                w.sql("UPDATE candidates SET country_code = 'US'").await;
            }
            let message = w.audio_in(Some(store.as_ref())).await;
            let key = testing::snapshot(&w.app.pool, "messaging_messages").await;
            let key: Value = serde_json::from_str(&key[0]).unwrap();
            let object = ats_core::storage::ObjectKey::parse_stored(
                key["media_object_key"].as_str().unwrap(),
            )
            .unwrap();
            let request = w.checked_export().await;
            let staff = w
                .staff_download(Some(&request.to_string()))
                .await
                .finish()
                .await
                .0;
            assert_eq!(listed_audio(&staff), [message]);
            let portal = w.portal_download().await.finish().await.0;
            let link = portal["screenings"][0]["messages"]
                .as_array()
                .unwrap()
                .iter()
                .find_map(|m| m["audio"]["link"]["url"].as_str())
                .unwrap();
            let path = link.strip_prefix(common::ORIGIN).unwrap();
            let requests = w.requests().await;
            let staff_proof = requests
                .iter()
                .find(|row| row["id"] == request.to_string())
                .unwrap();
            assert_eq!(staff_proof["proof_kind"], "identity_check");
            assert!(!staff_proof["proof_phone_revision"].is_null());
            assert_eq!(
                staff_proof["proof_phone_revision"],
                staff_proof["identity_checked_phone_revision"]
            );
            let portal_request = requests
                .iter()
                .find(|row| row["proof_kind"] == "email")
                .unwrap()["id"]
                .as_str()
                .unwrap();
            let unit = w.org.unit;
            let session = testing::snapshot(&w.app.pool, "messaging_sessions").await;
            let session: Value = serde_json::from_str(&session[0]).unwrap();
            let playback = format!(
                "/v1/business-units/{unit}/screening-sessions/{}/messages/{message}/audio",
                session["id"].as_str().unwrap()
            );
            let handover = format!(
                "/v1/business-units/{unit}/privacy-requests/{request}/screening-audio/{message}"
            );
            let expected = refusal(
                common::get(&w.app.router, "/v1/export-files/screening-audio/invalid").await,
            );
            let get = |uri: String| {
                let router = w.app.router.clone();
                let token = w.admin_token.clone();
                async move { refusal(call(&router, "GET", &uri, &token, None).await) }
            };
            assert_eq!(
                get(handover.replace(&request.to_string(), portal_request)).await,
                expected
            );
            let other = create_candidate(&w.app, &w.org.owner_token, unit,
                json!({"full_name":"Other Candidate","email":"other@example.com","country_code":"BR"})).await;
            assert_eq!(other.status, 201);
            let other_id =
                CandidateId::from_uuid(serde_json::from_value(other.json()["id"].clone()).unwrap());
            let (_, other_session) = insert_portal_session(
                &w.app.pool,
                w.org.id,
                unit,
                other_id,
                "other@example.com",
                w.app.clock.now(),
            )
            .await;
            assert_eq!(
                portal_call(
                    &w.app.router,
                    "GET",
                    "/v1/portal/export",
                    other_session.cookie_value(),
                    None
                )
                .await
                .status,
                200
            );
            let other_request = w
                .requests()
                .await
                .into_iter()
                .find(|row| row["candidate_id"] == other.json()["id"])
                .unwrap();
            let other_request_id = serde_json::from_value(other_request["id"].clone()).unwrap();
            let token = common::screening_config().page_key.export_audio(
                w.org.id.as_uuid(),
                other_request_id,
                message,
            );
            assert_eq!(
                refusal(
                    common::get(
                        &w.app.router,
                        &format!("/v1/export-files/screening-audio/{}", token.expose())
                    )
                    .await
                ),
                expected
            );
            assert_eq!(
                get(handover.replace(&request.to_string(), other_request["id"].as_str().unwrap()))
                    .await,
                expected
            );
            let key = call(
                &w.app.router,
                "POST",
                "/v1/api-keys",
                &w.admin_token,
                Some(json!({"name":"Screening","grant":{"role":"admin"}})),
            )
            .await;
            assert_eq!(key.status, 201);
            let mut api_request = session_request("GET", &handover, None, None);
            api_request.headers_mut().insert(
                "authorization",
                format!("Bearer {}", key.json()["key"].as_str().unwrap())
                    .parse()
                    .unwrap(),
            );
            assert_eq!(common::send(&w.app.router, api_request).await.status, 403);
            w.sql("UPDATE messaging_sessions SET recipient_unverified_at = now()")
                .await;
            assert_eq!(get(playback.clone()).await, expected);
            assert_eq!(get(handover.clone()).await, expected);
            assert_eq!(refusal(common::get(&w.app.router, path).await), expected);
            w.sql("UPDATE messaging_sessions SET recipient_unverified_at = NULL")
                .await;
            let receipt = w.erase().await;
            assert_eq!(receipt.status, 200, "{}", receipt.text);
            if scheduled {
                assert_eq!(receipt.json()["status"], "scheduled");
            } else {
                let pending = testing::snapshot(&w.app.pool, "object_deletions").await;
                assert_eq!(pending.len(), 1);
            }
            assert_eq!(get(handover).await, expected);
            assert_eq!(refusal(common::get(&w.app.router, path).await), expected);
            if !scheduled {
                assert_eq!(get(playback).await, expected);
            }
            assert_eq!(w.audited("screening.audio_accessed").await, 0);
            store.delete_permanently(&object).await.unwrap();
        }
    }
}

#[tokio::test]
async fn concurrent_portal_streams_sign_only_the_winning_membership() {
    for s3 in [false, true] {
        for earlier_wins in [false, true] {
            let (w, configured, _root) = audio_world(s3).await;
            let store = configured.store();
            let first = w.audio_in(Some(store.as_ref())).await;
            let earlier = w.portal_download().await;
            let second = w.audio_in(Some(store.as_ref())).await;
            let question = uuid::Uuid::new_v4();
            let criterion = uuid::Uuid::new_v4();
            let results = json!([{"criterion_id":criterion,"met":true,"unverified":false,
                "evidence":[{"message_id":second,"start":0,"end":6}]}]);
            w.sql(&format!("UPDATE messaging_messages SET transcript = 'Answer', transcript_status = 'done', question_id = '{question}' WHERE id = '{second}'")).await;
            w.sql(&format!("UPDATE messaging_sessions SET questions_snapshot = '[{{\"id\":\"{question}\",\"text\":\"Why?\",\"criteria\":[]}}]' WHERE id = (SELECT session_id FROM messaging_messages WHERE id = '{second}')")).await;
            w.sql(&format!("INSERT INTO screening_answer_scores (id, organization_id, business_unit_id, candidate_id, session_id, question_id, status, score, vague, criteria_results, scored_at) SELECT gen_random_uuid(), organization_id, business_unit_id, candidate_id, session_id, question_id, 'scored', 100, false, '{results}', now() FROM messaging_messages WHERE id = '{second}'")).await;
            let later = w.portal_download().await;
            let (winner, loser) = if earlier_wins {
                (earlier, later)
            } else {
                (later, earlier)
            };
            let winner = winner.finish().await.0;
            let requests = w.requests().await;
            assert_eq!(requests.len(), 1);
            let original = requests[0].clone();
            w.app.clock.advance(std::time::Duration::from_secs(120));
            let loser = loser.finish().await.0;
            let repeat = w.portal_download().await.finish().await.0;
            assert_eq!(w.requests().await, [original]);
            for (document, both) in [
                (&winner, !earlier_wins),
                (&loser, false),
                (&repeat, !earlier_wins),
            ] {
                let messages: Vec<_> = document["screenings"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .flat_map(|session| session["messages"].as_array().unwrap())
                    .collect();
                for session in document["screenings"].as_array().unwrap() {
                    if let Some(evidence) = session["questions"][0]["score"]["criteria_results"][0]
                        ["evidence"][0]
                        .as_object()
                    {
                        assert_eq!(evidence["quote"], "Answer");
                        assert!(messages.iter().any(|m| m["id"] == evidence["message_id"]));
                    }
                }
                let links: Vec<_> = messages
                    .iter()
                    .filter(|m| !m["audio"]["link"].is_null())
                    .collect();
                assert_eq!(links.len(), if both { 2 } else { 1 });
                assert!(links.iter().any(|m| m["id"] == first.to_string()));
                assert_eq!(links.iter().any(|m| m["id"] == second.to_string()), both);
                for message in links {
                    let original_link = winner["screenings"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .flat_map(|session| session["messages"].as_array().unwrap())
                        .find(|m| m["id"] == message["id"])
                        .unwrap();
                    assert_eq!(message["audio"]["link"], original_link["audio"]["link"]);
                }
            }
            w.clear_audio(store.as_ref()).await;
        }
    }
}

#[tokio::test]
async fn portal_audio_is_bound_to_the_winning_export_and_its_original_deadline() {
    for s3 in [false, true] {
        portal_audio(s3).await;
    }
}

async fn portal_audio(s3: bool) {
    let (w, configured, _root) = audio_world(s3).await;
    let store = configured.store();
    let message = w.audio_in(Some(store.as_ref())).await;
    let mut stream = w.portal_download().await;
    stream.next().await;
    w.app.clock.advance(std::time::Duration::from_secs(120));
    let (document, _) = stream.finish().await;
    let audio = &document["screenings"][0]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == message.to_string())
        .unwrap()["audio"];
    let link = &audio["link"];
    let request = &w.requests().await[0];
    let completed: jiff::Timestamp = request["completed_at"].as_str().unwrap().parse().unwrap();
    let expiry: jiff::Timestamp = link["expires_at"].as_str().unwrap().parse().unwrap();
    assert_eq!(expiry, completed + jiff::SignedDuration::from_hours(1));
    let path = link["url"]
        .as_str()
        .unwrap()
        .strip_prefix(common::ORIGIN)
        .unwrap();
    assert!(path.starts_with("/v1/export-files/screening-audio/"));
    assert!(!document.to_string().contains("/v1/files/"));
    w.sql(
        "UPDATE privacy_requests SET completed_at = clock_timestamp() - interval '1 hour' + interval '1 second' WHERE status = 'completed'",
    )
    .await;
    let response = w
        .app
        .router
        .clone()
        .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        ats_core::ai::ogg::opus_fixture(3, &[])
    );
    w.sql("UPDATE privacy_requests SET completed_at = clock_timestamp() - interval '1 hour' WHERE status = 'completed'").await;
    let expired = common::get(&w.app.router, path).await;
    assert_eq!(expired.status, 404);
    assert!(!expired.text.contains(path));
    let expected = refusal(expired);
    use ats_core::candidates::identity::ProofKind;
    let digest = testing::digest_keys()
        .proof_key_digest(w.org.id, ProofKind::Phone, PHONE)
        .to_array();
    w.sql("UPDATE candidates SET phone_enrolled_at = now(), phone_enrollment_seq = nextval('identity_order_seq')").await;
    w.sql(&format!("UPDATE privacy_requests SET completed_at = clock_timestamp(), proof_kind = 'phone', proof_key_digest = decode('{}', 'hex'), proof_phone_revision = (SELECT phone_revision FROM candidates) WHERE kind = 'export'", hex::encode(digest))).await;
    let response = w
        .app
        .router
        .clone()
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    w.sql("UPDATE candidates SET phone_revision = phone_revision + 1")
        .await;
    assert_eq!(refusal(common::get(&w.app.router, path).await), expected);
    w.sql("UPDATE privacy_requests SET proof_kind = NULL, proof_key_digest = NULL, proof_phone_revision = NULL").await;
    assert_eq!(refusal(common::get(&w.app.router, path).await), expected);
    assert_eq!(w.audited("screening.audio_accessed").await, 2);
    w.clear_audio(store.as_ref()).await;
}

#[tokio::test]
async fn audio_proofs_stay_revoked_when_the_original_contact_is_restored() {
    for s3 in [false, true] {
        let (w, configured, _root) = audio_world(s3).await;
        let store = configured.store();
        let message = w.audio_in(Some(store.as_ref())).await;
        let request = w.checked_export().await;
        w.staff_download(Some(&request.to_string()))
            .await
            .finish()
            .await;
        let (doc, _) = w.portal_download().await.finish().await;
        let link = doc["screenings"][0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find_map(|m| m["audio"]["link"]["url"].as_str())
            .unwrap();
        let portal = link.strip_prefix(common::ORIGIN).unwrap();
        let list = format!(
            "/v1/business-units/{}/privacy-requests/{request}/screening-audio",
            w.org.unit
        );
        let staff = format!("{list}/{message}");
        let candidate = format!("/v1/business-units/{}/candidates/{}", w.org.unit, w.id);
        w.sql("UPDATE privacy_requests SET completed_at = clock_timestamp() WHERE status = 'completed'").await;
        let get = |path: String| {
            let router = w.app.router.clone();
            let token = w.admin_token.clone();
            async move {
                router
                    .oneshot(session_request("GET", &path, Some(&token), None))
                    .await
                    .unwrap()
                    .status()
            }
        };
        assert_eq!(get(portal.to_owned()).await, 200);
        assert_eq!(get(staff.clone()).await, 200);
        let repeat = w.portal_download().await.finish().await.0;
        let repeated = repeat["screenings"][0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find_map(|m| m["audio"]["link"]["url"].as_str())
            .unwrap();
        assert_eq!(repeated, link);
        assert_eq!(get(portal.to_owned()).await, 200);
        for email in ["changed@example.test", "ana@example.com"] {
            let corrected = call(
                &w.app.router,
                "PATCH",
                &candidate,
                &w.org.owner_token,
                Some(json!({"email":email})),
            )
            .await;
            assert_eq!(corrected.status, 200, "{}", corrected.text);
            assert_eq!(get(portal.to_owned()).await, 404);
            assert_eq!(get(staff.clone()).await, 200);
        }
        for phone in ["+14155550111", PHONE] {
            let corrected = call(
                &w.app.router,
                "PATCH",
                &candidate,
                &w.org.owner_token,
                Some(json!({"phone":phone})),
            )
            .await;
            assert_eq!(corrected.status, 200, "{}", corrected.text);
            assert_eq!(get(staff.clone()).await, 404);
            assert_eq!(
                call(&w.app.router, "GET", &list, &w.admin_token, None)
                    .await
                    .json()["items"],
                json!([])
            );
        }
        let (_, fresh_session) = insert_portal_session(
            &w.app.pool,
            w.org.id,
            w.org.unit,
            w.id,
            "ana@example.com",
            w.app.clock.now(),
        )
        .await;
        let fresh = portal_call(
            &w.app.router,
            "GET",
            "/v1/portal/export",
            fresh_session.cookie_value(),
            None,
        )
        .await;
        assert_eq!(fresh.status, 200);
        assert_eq!(get(portal.to_owned()).await, 404);
        assert_eq!(w.audited("screening.audio_accessed").await, 5);
        w.clear_audio(store.as_ref()).await;
    }
}

#[tokio::test]
async fn audio_admission_rechecks_authority_and_deadlines_after_storage_io() {
    use ats_core::storage::{ConfiguredStore, DEFAULT_MAX_OBJECT_BYTES, S3ObjectStore};
    use sha2::{Digest, Sha256};
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    for change in ["portal", "handover", "membership", "authority", "recording"] {
        let (mut w, configured, _root) = audio_world(false).await;
        let message = w.audio_in(Some(configured.store().as_ref())).await;
        let request = w.checked_export().await;
        w.staff_download(Some(&request.to_string()))
            .await
            .finish()
            .await;
        let (doc, _) = w.portal_download().await.finish().await;
        let link = doc["screenings"][0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find_map(|m| m["audio"]["link"]["url"].as_str())
            .unwrap();
        let portal = link.strip_prefix(common::ORIGIN).unwrap();
        let staff = format!(
            "/v1/business-units/{}/privacy-requests/{request}/screening-audio/{message}",
            w.org.unit
        );
        w.sql("UPDATE privacy_requests SET completed_at = clock_timestamp() WHERE status = 'completed'").await;
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let mut settings = testing::s3::settings_from_env();
        settings.endpoint = format!("http://{}", listener.local_addr().unwrap());
        let store = S3ObjectStore::new(
            settings,
            DEFAULT_MAX_OBJECT_BYTES,
            Arc::new(ats_core::ai::SystemClock),
        )
        .unwrap();
        w.app.configure_scheduling(|mut state| {
            state.screening = Some(common::screening_config());
            state.with_storage(ConfiguredStore::S3(Arc::new(store)))
        });
        let read = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let statement = match change {
                "portal" => {
                    "UPDATE privacy_requests SET completed_at = clock_timestamp() - interval '1 hour' WHERE proof_kind = 'email'"
                }
                "handover" => {
                    "UPDATE privacy_requests SET completed_at = clock_timestamp() - interval '7 days' WHERE proof_kind = 'identity_check'"
                }
                "membership" => "DELETE FROM screening_audio_exports",
                "authority" => "UPDATE users SET org_role = 'member' WHERE org_role = 'admin'",
                "recording" => {
                    "UPDATE messaging_messages SET media_sha256 = sha256('new recording') WHERE content_kind = 'audio'"
                }
                _ => unreachable!(),
            };
            w.sql(statement).await;
            let bytes = ats_core::ai::ogg::opus_fixture(3, &[]);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: audio/ogg\r\nContent-Length: {}\r\nx-amz-meta-sha256: {:x}\r\nConnection: close\r\n\r\n",
                bytes.len(),
                Sha256::digest(&bytes)
            );
            socket.write_all(head.as_bytes()).await.unwrap();
            socket.write_all(&bytes).await.unwrap();
        };
        let request = if change == "portal" {
            Request::get(portal).body(Body::empty()).unwrap()
        } else {
            session_request("GET", &staff, Some(&w.admin_token), None)
        };
        let (response, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(common::send(&w.app.router, request), read)
        })
        .await
        .unwrap();
        assert_eq!(response.status, 404, "{change}");
        assert_eq!(response.json()["instance"], "/v1/screening-audio");
        assert_eq!(w.audited("screening.audio_accessed").await, 0);
    }
}
