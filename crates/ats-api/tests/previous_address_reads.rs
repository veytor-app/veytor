//! What a candidate and their export read after their email was corrected (resume matching spec
//! sections 4 and 7.10): nothing of an evaluation of a document under the previous address, and no
//! review request filed under it.

mod common;

use std::sync::Arc;

use ats_core::email::RecordingEmailSender;
use std::time::Duration;

use ats_core::ai::{Clock, FakeProvider};
use ats_core::candidates::identity::ProofKind;
use ats_core::country_packs::Purpose;
use ats_core::ids::{AiAuditEntryId, CandidateId};
use ats_core::privacy::audit::Actor;
use ats_core::privacy::consents::ConsentAction;
use ats_core::testing;
use ats_core::testing::ai_feature::{self, ScoreOutcome, ScoringFeature, append_consent};
use axum::http::HeaderValue;
use common::portal::{create_candidate, portal_call, portal_request};
use common::team::{Org, assert_problem, org};
use common::{AuthApp, call, send};
use serde_json::{Value, json};
use uuid::Uuid;

const OLD: &str = "old@example.com";
const NEW: &str = "new@example.com";

struct World {
    app: AuthApp,
    org: Org,
    candidate: CandidateId,
}

impl World {
    async fn new(slug: &str) -> Self {
        Self::on(AuthApp::new().await, slug).await
    }

    async fn on(app: AuthApp, slug: &str) -> Self {
        let org = org(&app, slug).await;
        let created = create_candidate(
            &app,
            &org.owner_token,
            org.unit,
            json!({ "full_name": "Ana Example", "email": OLD, "country_code": "BR" }),
        )
        .await;
        assert_eq!(created.status, 201, "{}", created.text);
        let candidate =
            CandidateId::from_uuid(serde_json::from_value(created.json()["id"].clone()).unwrap());
        append_consent(
            &app.pool,
            org.id,
            org.unit,
            candidate,
            Purpose::AiScoring,
            ConsentAction::Granted,
            1,
            None,
            app.clock.now(),
        )
        .await;
        Self {
            app,
            org,
            candidate,
        }
    }

    /// A new portal session, which proves the email the candidate holds now.
    async fn sign_in(&self) -> String {
        let (_, token) = common::portal::insert_portal_session(
            &self.app.pool,
            self.org.id,
            self.org.unit,
            self.candidate,
            "session@ats.veytor.test",
            self.app.clock.now(),
        )
        .await;
        token.cookie_value().to_owned()
    }

    /// An evaluation whose outcome holds `marker`.
    async fn evaluation(&self, marker: &str) -> AiAuditEntryId {
        self.app.clock.advance(Duration::from_secs(1));
        let fake = Arc::new(FakeProvider::new());
        fake.respond_for(
            ai_feature::LLM_PURPOSE,
            json!({ "score": 75, "citations": [marker] }),
        );
        let feature = ScoringFeature::new(
            self.app.pool.clone(),
            ai_feature::fake_gateway(fake, self.app.clock.clone()),
            self.app.clock.clone(),
        );
        let ScoreOutcome::Stored(entry) = feature
            .score(self.org.id, self.org.unit, self.candidate, Actor::System)
            .await
            .unwrap()
        else {
            panic!("the evaluation was not stored");
        };
        entry
    }

    async fn execute(&self, sql: &str) {
        let mut tx = self.app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(sql).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }

    /// Makes `entry` the entry of a parse of a document that an inbound email of `sender` brought.
    async fn came_under(&self, entry: AiAuditEntryId, sender: &str) {
        let (document, parse) = (Uuid::new_v4(), Uuid::new_v4());
        let digest = hex::encode(
            testing::digest_keys()
                .proof_key_digest(self.org.id, ProofKind::Email, sender)
                .to_array(),
        );
        let (org, unit, candidate) = (
            self.org.id.as_uuid(),
            self.org.unit.as_uuid(),
            self.candidate.as_uuid(),
        );
        self.execute(&format!(
            "INSERT INTO candidate_documents (id, organization_id, business_unit_id,
                 candidate_id, kind, object_key, content_kind, size_bytes, sha256, channel,
                 review_status, sender_key_digest, created_at)
             VALUES ('{document}', '{org}', '{unit}', '{candidate}', 'resume', '{document}',
                 'pdf', 1, repeat('a', 64), 'inbound_email', 'accepted',
                 decode('{digest}', 'hex'), now())"
        ))
        .await;
        self.execute(&format!(
            "INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id,
                 document_id, status, extractor, parser_version, received_on, created_at)
             VALUES ('{parse}', '{org}', '{unit}', '{candidate}', '{document}', 'pending',
                 'pdf_text', '1', current_date, now())"
        ))
        .await;
        self.execute(&format!(
            "INSERT INTO ai_call_finalizations (organization_id, subject_kind, subject_id,
                 call_attempt_key, ai_audit_entry_id, created_at)
             VALUES ('{org}', 'resume_parse', '{parse}', 'parse:1', '{}', now())",
            entry.as_uuid()
        ))
        .await;
    }

    /// A new portal session, which proves the phone the candidate holds now.
    async fn sign_in_by_phone(&self) -> String {
        let (_, token) = common::portal::insert_phone_portal_session(
            &self.app.pool,
            self.org.id,
            self.org.unit,
            self.candidate,
            "session@ats.veytor.test",
            self.app.clock.now(),
        )
        .await;
        token.cookie_value().to_owned()
    }

    async fn correct_email(&self, email: &str) {
        self.correct(json!({ "email": email })).await;
    }

    async fn correct(&self, change: Value) {
        let changed = call(
            &self.app.router,
            "PATCH",
            &format!(
                "/v1/business-units/{}/candidates/{}",
                self.org.unit, self.candidate
            ),
            &self.org.owner_token,
            Some(change),
        )
        .await;
        assert_eq!(changed.status, 200, "{}", changed.text);
    }

    async fn get(&self, session: &str, path: &str) -> common::TestResponse {
        portal_call(&self.app.router, "GET", path, session, None).await
    }

    /// A request filed in the portal, answered by staff with `marker` in both texts.
    async fn answered_request(
        &self,
        session: &str,
        entry: Option<AiAuditEntryId>,
        marker: &str,
    ) -> String {
        let mut body = json!({ "kind": "human_review", "message": format!("{marker}-message") });
        if let Some(entry) = entry {
            body["ai_audit_entry_id"] = json!(entry);
        }
        let created = portal_call(
            &self.app.router,
            "POST",
            "/v1/portal/requests",
            session,
            Some(body),
        )
        .await;
        assert_eq!(created.status, 201, "{}", created.text);
        let id = created.json()["id"].as_str().unwrap().to_owned();
        let resolved = call(
            &self.app.router,
            "POST",
            &format!(
                "/v1/business-units/{}/privacy-requests/{id}/resolve",
                self.org.unit
            ),
            &self.org.owner_token,
            Some(json!({ "resolution": "confirmed", "response": format!("{marker}-reply") })),
        )
        .await;
        assert_eq!(resolved.status, 200, "{}", resolved.text);
        id
    }

    async fn exports(&self, session: &str) -> [Value; 2] {
        let (_files, router) = common::router_with_stored_files(&self.app).await;
        let portal = portal_call(&router, "GET", "/v1/portal/export", session, None).await;
        assert_eq!(portal.status, 200, "{}", portal.text);
        let path = format!(
            "/v1/business-units/{}/candidates/{}/export",
            self.org.unit, self.candidate
        );
        let staff = call(&router, "POST", &path, &self.org.owner_token, None).await;
        assert_eq!(staff.status, 200, "{}", staff.text);
        [portal.json(), staff.json()]
    }
}

/// Entries are checked page by page, so a long run of them under a previous address neither
/// shortens a page of the evaluations nor ends the list early.
#[tokio::test]
async fn a_long_run_of_previous_entries_does_not_shorten_the_evaluation_pages() {
    let w = World::new("previous-pages").await;
    let oldest = w.evaluation("Name: Ana Example").await;
    let first = w.evaluation("MARKER-first").await;
    w.came_under(first, OLD).await;
    // More than one scan page, all of the parse of that document.
    for attempt in 0..60 {
        let entry = w.evaluation("MARKER").await;
        w.execute(&format!(
            "INSERT INTO ai_call_finalizations (organization_id, subject_kind, subject_id,
                 call_attempt_key, ai_audit_entry_id, created_at)
             SELECT organization_id, subject_kind, subject_id, 'more:{attempt}', '{}', now()
             FROM ai_call_finalizations WHERE call_attempt_key = 'parse:1'",
            entry.as_uuid()
        ))
        .await;
    }
    let newest = w.evaluation("Name: Ana Example").await;
    w.correct_email(NEW).await;
    let session = w.sign_in().await;

    let me = w.get(&session, "/v1/portal/me").await;
    assert_eq!(me.status, 200, "{}", me.text);
    let evaluations = me.json()["ai_evaluations"].clone();
    assert_eq!(evaluations.as_array().unwrap().len(), 2, "{evaluations}");
    assert_eq!(me.json()["ai_evaluations_next"], Value::Null);

    let page = w.get(&session, "/v1/portal/ai-evaluations?limit=1").await;
    assert_eq!(page.json()["items"][0]["id"], newest.to_string());
    let cursor = page.json()["next_cursor"].as_str().unwrap().to_owned();
    let page = w
        .get(
            &session,
            &format!("/v1/portal/ai-evaluations?limit=1&cursor={cursor}"),
        )
        .await;
    assert_eq!(page.json()["items"][0]["id"], oldest.to_string());
    assert_eq!(page.json()["next_cursor"], Value::Null);
}

fn listed(requests: &Value, id: &str) -> bool {
    requests
        .as_array()
        .unwrap()
        .iter()
        .any(|request| request["id"] == id)
}

fn omitted(export: &Value, section: &str) -> u64 {
    export["omitted"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|omission| omission["section"] == section)
        .map(|omission| omission["count"].as_u64().unwrap())
        .sum()
}

#[tokio::test]
async fn evaluations_and_their_requests_under_a_previous_address_are_not_read() {
    let w = World::new("previous-entries").await;
    let session = w.sign_in().await;
    let previous = w.evaluation("MARKER-profile").await;
    w.came_under(previous, OLD).await;
    let kept = w.evaluation("Name: Ana Example").await;
    let request = w
        .answered_request(&session, Some(previous), "MARKER-linked")
        .await;

    w.correct_email(NEW).await;
    let session = w.sign_in().await;

    let me = w.get(&session, "/v1/portal/me").await;
    assert_eq!(me.status, 200, "{}", me.text);
    let evaluations = &me.json()["ai_evaluations"];
    assert_eq!(evaluations.as_array().unwrap().len(), 1, "{evaluations}");
    assert_eq!(evaluations[0]["id"], kept.to_string());
    assert!(!listed(&me.json()["requests"], &request));
    assert!(!me.text.contains("MARKER"), "{}", me.text);

    // The older pages hold the one entry that stays, and no empty page before or after it.
    let page = w.get(&session, "/v1/portal/ai-evaluations?limit=1").await;
    assert_eq!(page.status, 200, "{}", page.text);
    assert_eq!(page.json()["items"][0]["id"], kept.to_string());
    assert_eq!(page.json()["next_cursor"], Value::Null);

    let detail = w
        .get(&session, &format!("/v1/portal/requests/{request}"))
        .await;
    assert_problem(&detail, 404, "not-found");

    let refused = portal_call(
        &w.app.router,
        "POST",
        "/v1/portal/requests",
        &session,
        Some(json!({
            "kind": "human_review",
            "ai_audit_entry_id": previous,
            "message": "Please review it.",
        })),
    )
    .await;
    assert_problem(&refused, 404, "not-found");

    for export in w.exports(&session).await {
        assert!(!export.to_string().contains("MARKER"), "{export}");
        assert!(!listed(&export["requests"], &request));
        assert_eq!(omitted(&export, "privacy_requests"), 1, "{export}");
        assert_eq!(omitted(&export, "ai_audit_entries"), 1, "{export}");
        assert_eq!(export["status"], "partial");
    }

    let register = call(
        &w.app.router,
        "GET",
        "/v1/privacy-requests?kind=human_review",
        &w.org.owner_token,
        None,
    )
    .await;
    assert_eq!(register.json()["items"].as_array().unwrap().len(), 1);
    assert!(register.text.contains("MARKER-linked-message"));

    w.correct_email(OLD).await;
    let session = w.sign_in().await;
    let me = w.get(&session, "/v1/portal/me").await;
    assert_eq!(me.json()["ai_evaluations"].as_array().unwrap().len(), 2);
    assert!(listed(&me.json()["requests"], &request));
    let detail = w
        .get(&session, &format!("/v1/portal/requests/{request}"))
        .await;
    assert_eq!(detail.json()["response"], "MARKER-linked-reply");
    for export in w.exports(&session).await {
        assert!(export.to_string().contains("MARKER-profile"));
        assert!(listed(&export["requests"], &request));
        assert_eq!(omitted(&export, "privacy_requests"), 0, "{export}");
    }
}

#[tokio::test]
async fn a_portal_request_without_an_entry_is_read_only_under_the_key_that_filed_it() {
    let w = World::new("previous-unlinked").await;
    let session = w.sign_in().await;
    let filed = w.answered_request(&session, None, "MARKER-unlinked").await;
    // A row filed before the key was stored, and one staff recorded.
    let legacy = w.answered_request(&session, None, "MARKER-legacy").await;
    w.execute(&format!(
        "UPDATE privacy_requests SET proof_kind = NULL, proof_key_digest = NULL
         WHERE id = '{legacy}'"
    ))
    .await;
    let recorded = call(
        &w.app.router,
        "POST",
        &format!(
            "/v1/business-units/{}/candidates/{}/privacy-requests",
            w.org.unit, w.candidate
        ),
        &w.org.owner_token,
        Some(json!({
            "kind": "dispute",
            "received_via": "letter",
            "received_on": w.app.clock.now().to_string()[..10],
            "identity_checked": true,
            "message": "Recorded from a letter.",
        })),
    )
    .await;
    assert_eq!(recorded.status, 201, "{}", recorded.text);
    let recorded = recorded.json()["id"].as_str().unwrap().to_owned();

    for (email, holds_the_key) in [(OLD, true), (NEW, false), (OLD, true)] {
        w.correct_email(email).await;
        let session = w.sign_in().await;
        let me = w.get(&session, "/v1/portal/me").await;
        let requests = me.json()["requests"].clone();
        assert_eq!(listed(&requests, &filed), holds_the_key, "{email}");
        assert!(!listed(&requests, &legacy), "{email}");
        assert!(listed(&requests, &recorded), "{email}");
        for (id, read) in [(&filed, holds_the_key), (&legacy, false), (&recorded, true)] {
            let detail = w.get(&session, &format!("/v1/portal/requests/{id}")).await;
            assert_eq!(
                detail.status,
                if read { 200 } else { 404 },
                "{}",
                detail.text
            );
        }
        for export in w.exports(&session).await {
            assert_eq!(listed(&export["requests"], &filed), holds_the_key);
            assert!(!listed(&export["requests"], &legacy));
            assert!(listed(&export["requests"], &recorded));
            assert_eq!(
                export.to_string().contains("MARKER-unlinked"),
                holds_the_key
            );
            assert!(!export.to_string().contains("MARKER-legacy"));
            assert_eq!(
                omitted(&export, "privacy_requests"),
                if holds_the_key { 1 } else { 2 }
            );
        }
    }
}

fn next_peer() -> String {
    "203.0.113.7".to_owned()
}

#[tokio::test]
async fn a_replay_of_a_withheld_request_answers_not_found() {
    let w = World::new("previous-replay").await;
    let session = w.sign_in().await;
    let key = Uuid::new_v4().to_string();
    let body = json!({ "kind": "human_review", "message": "MARKER-replay" });
    let file = async |session: &str| {
        let mut request = portal_request(
            "POST",
            "/v1/portal/requests",
            Some(session),
            Some(&body),
            &next_peer(),
        );
        request
            .headers_mut()
            .insert("idempotency-key", HeaderValue::from_str(&key).unwrap());
        send(&w.app.router, request).await
    };
    let created = file(&session).await;
    assert_eq!(created.status, 201, "{}", created.text);
    let id = created.json()["id"].clone();

    w.correct_email(NEW).await;
    let replayed = file(&w.sign_in().await).await;
    assert_problem(&replayed, 404, "not-found");
    assert!(!replayed.text.contains("MARKER"), "{}", replayed.text);

    w.correct_email(OLD).await;
    let replayed = file(&w.sign_in().await).await;
    assert_eq!(replayed.status, 200, "{}", replayed.text);
    assert_eq!(replayed.json()["id"], id);
}

#[tokio::test]
async fn a_request_filed_by_phone_is_read_only_while_that_phone_is_held() {
    const PHONE: &str = "+5511912345678";
    const OTHER_PHONE: &str = "+5511987654321";
    let w = World::new("previous-phone").await;
    w.correct(json!({ "phone": PHONE })).await;
    let session = w.sign_in_by_phone().await;
    let filed = w.answered_request(&session, None, "MARKER-phone").await;

    for (phone, holds_the_key) in [(PHONE, true), (OTHER_PHONE, false), (PHONE, true)] {
        w.correct(json!({ "phone": phone })).await;
        // An email session reads it too: the rule is about the keys held, not the session's.
        for session in [w.sign_in_by_phone().await, w.sign_in().await] {
            let me = w.get(&session, "/v1/portal/me").await;
            assert_eq!(me.status, 200, "{}", me.text);
            assert_eq!(listed(&me.json()["requests"], &filed), holds_the_key);
            let detail = w
                .get(&session, &format!("/v1/portal/requests/{filed}"))
                .await;
            assert_eq!(
                detail.status,
                if holds_the_key { 200 } else { 404 },
                "{}",
                detail.text
            );
        }
    }
}

#[tokio::test]
async fn resolving_a_withheld_request_sends_no_message() {
    let mail = Arc::new(RecordingEmailSender::new());
    let w = World::on(AuthApp::with_email(mail.clone()).await, "previous-mail").await;
    let answers = async || {
        w.app.background.idle().await;
        mail.sent()
            .into_iter()
            .filter(|sent| sent.email.subject() == "Your privacy request has a response")
            .map(|sent| sent.email.to()[0].address().to_owned())
            .collect::<Vec<_>>()
    };
    // The normal case: the candidate still holds the key that filed the request.
    let session = w.sign_in().await;
    w.answered_request(&session, None, "MARKER-held").await;
    assert_eq!(answers().await, [OLD]);

    let filed = portal_call(
        &w.app.router,
        "POST",
        "/v1/portal/requests",
        &session,
        Some(json!({ "kind": "dispute", "message": "MARKER-corrected" })),
    )
    .await;
    assert_eq!(filed.status, 201, "{}", filed.text);
    let id = filed.json()["id"].as_str().unwrap().to_owned();
    w.correct_email(NEW).await;
    let resolved = call(
        &w.app.router,
        "POST",
        &format!(
            "/v1/business-units/{}/privacy-requests/{id}/resolve",
            w.org.unit
        ),
        &w.org.owner_token,
        Some(json!({ "resolution": "confirmed", "response": "Checked." })),
    )
    .await;
    assert_eq!(resolved.status, 200, "{}", resolved.text);
    assert_eq!(answers().await, [OLD], "nothing reaches the new address");
}

#[tokio::test]
async fn restored_email_cannot_revive_an_export_proof() {
    let w = World::new("export-restore").await;
    let session = w.sign_in().await;
    let review = w.answered_request(&session, None, "MARKER-review").await;
    let export = bound_export(&w).await;
    let original = request_row(&w.app.pool, &export).await;
    assert_eq!(original["proof_kind"], "email");
    assert!(original["proof_key_digest"].is_string());

    w.correct(json!({ "phone": "+5511912345678" })).await;
    assert_eq!(request_row(&w.app.pool, &export).await, original);
    for address in [NEW, OLD] {
        w.correct_email(address).await;
        assert_revoked(&w.app.pool, &export).await;
    }
    assert_eq!(
        request_row(&w.app.pool, &review).await["proof_kind"],
        "email"
    );

    let fresh = bound_export(&w).await;
    assert_eq!(
        request_row(&w.app.pool, &fresh).await["proof_key_digest"],
        original["proof_key_digest"]
    );
    assert_revoked(&w.app.pool, &export).await;
    w.correct(json!({ "email": null })).await;
    assert_revoked(&w.app.pool, &fresh).await;
}

// S3 will bind the completing session. Seed that binding on a real completed export here.
async fn bound_export(w: &World) -> String {
    let (session, token) = common::portal::insert_portal_session(
        &w.app.pool,
        w.org.id,
        w.org.unit,
        w.candidate,
        "export@ats.veytor.test",
        w.app.clock.now(),
    )
    .await;
    let response = w.get(token.cookie_value(), "/v1/portal/export").await;
    assert_eq!(response.status, 200, "{}", response.text);
    let row = testing::snapshot(&w.app.pool, "privacy_requests")
        .await
        .into_iter()
        .map(|row| serde_json::from_str::<Value>(&row).unwrap())
        .find(|row| row["export_session_id"] == json!(session))
        .unwrap();
    assert_eq!(row["kind"], "export");
    assert_eq!(row["status"], "completed");
    let id = row["id"].as_str().unwrap();
    let mut tx = testing::tenant_tx(&w.app.pool, w.org.id).await;
    ats_core::repo::privacy_requests::bind_proof(&mut tx, w.org.unit, id.parse().unwrap(), session)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    id.to_owned()
}

async fn request_row(pool: &sqlx::PgPool, id: &str) -> Value {
    testing::snapshot(pool, "privacy_requests")
        .await
        .into_iter()
        .map(|row| serde_json::from_str::<Value>(&row).unwrap())
        .find(|row| row["id"] == id)
        .unwrap()
}

async fn assert_revoked(pool: &sqlx::PgPool, id: &str) {
    let row = request_row(pool, id).await;
    assert_eq!(row["status"], "completed");
    assert!(row["proof_kind"].is_null());
    assert!(row["proof_key_digest"].is_null());
    assert!(row["proof_phone_revision"].is_null());
}

#[tokio::test]
async fn sweep_expires_only_the_export_proofs_past_their_hour() {
    use ats_core::privacy::{erasure::Erasure, sweep};

    let w = World::on(
        AuthApp::with_email(Arc::new(RecordingEmailSender::new())).await,
        "export-expiry",
    )
    .await;
    let session = w.sign_in().await;
    let review = w.answered_request(&session, None, "MARKER-review").await;
    w.correct(json!({"phone": "+14155550100"})).await;
    let old = bound_export(&w).await;
    let mut tx = testing::tenant_tx(&w.app.pool, w.org.id).await;
    assert!(
        !ats_core::privacy::export::handover_eligible(
            &mut tx,
            w.org.unit,
            w.candidate,
            old.parse().unwrap(),
            Some(w.app.clock.now()),
        )
        .await
        .unwrap()
    );
    tx.commit().await.unwrap();
    let due = w.app.clock.now() + jiff::SignedDuration::from_hours(1);
    w.app.clock.advance(Duration::from_secs(1));
    let fresh = bound_export(&w).await;
    let org = w.org.id;
    let other = World::on(w.app, "export-other").await;
    let other_export = bound_export(&other).await;
    other.app.background.idle().await;
    let pool = &other.app.pool;
    let erasure = Erasure::new(pool.clone(), testing::digest_keys());
    let before = due - jiff::SignedDuration::from_secs(1);
    let organizations = sweep::organizations_due(pool, before).await.unwrap();
    assert!(!organizations.contains(&org));
    sweep::sweep_organization(&erasure, org, before)
        .await
        .unwrap();
    assert_eq!(request_row(pool, &old).await["proof_kind"], "email");

    let organizations = sweep::organizations_due(pool, due).await.unwrap();
    assert!(organizations.contains(&org));
    assert!(!organizations.contains(&other.org.id));
    for _ in 0..2 {
        sweep::sweep_organization(&erasure, org, due).await.unwrap();
    }
    assert_revoked(pool, &old).await;
    assert_eq!(request_row(pool, &fresh).await["proof_kind"], "email");
    assert_eq!(request_row(pool, &review).await["proof_kind"], "email");
    assert_eq!(
        request_row(pool, &other_export).await["proof_kind"],
        "email"
    );
    let organizations = sweep::organizations_due(pool, due).await.unwrap();
    assert!(!organizations.contains(&org));
    let later = due + jiff::SignedDuration::from_secs(1);
    let organizations = sweep::organizations_due(pool, later).await.unwrap();
    assert!(organizations.contains(&other.org.id));
    sweep::sweep_organization(&erasure, org, later)
        .await
        .unwrap();
    assert_revoked(pool, &fresh).await;
    assert_eq!(
        request_row(pool, &other_export).await["proof_kind"],
        "email"
    );
}

#[tokio::test]
async fn erasure_clears_the_key_stored_with_a_request() {
    let w = World::new("previous-erased").await;
    let session = w.sign_in().await;
    w.answered_request(&session, None, "MARKER").await;
    let export = bound_export(&w).await;
    assert_eq!(
        request_row(&w.app.pool, &export).await["proof_kind"],
        "email"
    );
    let erased = call(
        &w.app.router,
        "POST",
        &format!(
            "/v1/business-units/{}/candidates/{}/erasure",
            w.org.unit, w.candidate
        ),
        &w.org.owner_token,
        Some(json!({ "confirm": true })),
    )
    .await;
    assert_eq!(erased.status, 200, "{}", erased.text);
    assert_revoked(&w.app.pool, &export).await;
    let mut tx = w.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let bound: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM privacy_requests
         WHERE proof_kind IS NOT NULL OR proof_key_digest IS NOT NULL",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(bound, 0);
}
