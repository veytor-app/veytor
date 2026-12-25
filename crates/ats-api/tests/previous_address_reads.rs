//! What a candidate and their export read after their email was corrected (resume matching spec
//! sections 4 and 7.10): nothing of an evaluation of a document under the previous address, and no
//! review request filed under it.

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::{Clock, FakeProvider};
use ats_core::candidates::identity::ProofKind;
use ats_core::country_packs::Purpose;
use ats_core::ids::{AiAuditEntryId, CandidateId};
use ats_core::privacy::audit::Actor;
use ats_core::privacy::consents::ConsentAction;
use ats_core::testing;
use ats_core::testing::ai_feature::{self, ScoreOutcome, ScoringFeature, append_consent};
use common::portal::{create_candidate, portal_call};
use common::team::{Org, assert_problem, org};
use common::{AuthApp, call};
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
        let app = AuthApp::new().await;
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

    async fn correct_email(&self, email: &str) {
        let changed = call(
            &self.app.router,
            "PATCH",
            &format!(
                "/v1/business-units/{}/candidates/{}",
                self.org.unit, self.candidate
            ),
            &self.org.owner_token,
            Some(json!({ "email": email })),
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
        let portal = self.get(session, "/v1/portal/export").await;
        assert_eq!(portal.status, 200, "{}", portal.text);
        let path = format!(
            "/v1/business-units/{}/candidates/{}/export",
            self.org.unit, self.candidate
        );
        let staff = call(&self.app.router, "POST", &path, &self.org.owner_token, None).await;
        assert_eq!(staff.status, 200, "{}", staff.text);
        [portal.json(), staff.json()]
    }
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

#[tokio::test]
async fn erasure_clears_the_key_stored_with_a_request() {
    let w = World::new("previous-erased").await;
    let session = w.sign_in().await;
    w.answered_request(&session, None, "MARKER").await;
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
