//! `ats_get_candidate_dossier` and `ats_move_application_stage` (MCP spec §7.4, §9 S3).

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use ats_core::auth::OrgRole;
use ats_core::auth::password::PasswordHasher;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId, UserId};
use ats_core::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use ats_core::testing;
use ats_core::testing::pipeline::PipelineApplicationFixture;
use proptest::prelude::*;
use serde_json::{Value, json};
use uuid::Uuid;

use common::mcp::{PASSWORD, message, new_key, tool, with_session};
use common::{AuthApp, call, session_for};

const DOSSIER: &str = "ats_get_candidate_dossier";
const MOVE: &str = "ats_move_application_stage";

struct Org {
    id: OrganizationId,
    unit: BusinessUnitId,
    owner: UserId,
    session: String,
    /// The owner's MCP key.
    key: String,
    key_id: String,
}

async fn org(app: &AuthApp, slug: &str) -> Org {
    let (id, unit) = testing::create_organization(&app.pool, slug).await;
    let hash = app.passwords.hash(PASSWORD).unwrap();
    let email = format!("owner@{slug}.example");
    let owner = testing::insert_user(&app.pool, id, &email, OrgRole::Owner, Some(&hash)).await;
    let session = session_for(&app.pool, id, owner).await;
    let (key_id, key) = new_key(app, &session).await;
    Org {
        id,
        unit,
        owner,
        session,
        key,
        key_id,
    }
}

impl Org {
    fn path(&self, suffix: &str) -> String {
        format!("/v1/business-units/{}{suffix}", self.unit)
    }

    async fn get(&self, app: &AuthApp, suffix: &str) -> Value {
        let response = call(&app.router, "GET", &self.path(suffix), &self.session, None).await;
        assert_eq!(response.status, 200, "{}", response.text);
        response.json()
    }

    /// A candidate with one application, in the first stage of a new job.
    async fn application(&self, app: &AuthApp, email: &str) -> PipelineApplicationFixture {
        // A contact key is held by one candidate of the unit.
        static PHONES: AtomicU32 = AtomicU32::new(100);
        let phone = format!("+14155550{}", PHONES.fetch_add(1, Ordering::Relaxed));
        let body = json!({ "full_name": "Ada Example", "email": email, "phone": phone });
        let response = call(
            &app.router,
            "POST",
            &self.path("/candidates"),
            &self.session,
            Some(body),
        )
        .await;
        assert_eq!(response.status, 201, "{}", response.text);
        let id = response.json()["id"].as_str().unwrap().to_owned();
        testing::pipeline::insert_application(
            &app.pool,
            self.id,
            self.unit,
            CandidateId::from_uuid(Uuid::parse_str(&id).unwrap()),
            self.owner,
            "2026-01-01T00:00:00Z".parse().unwrap(),
        )
        .await
    }

    async fn stage(&self, app: &AuthApp, job: Uuid, category: &str) -> Uuid {
        let stages = self.get(app, &format!("/jobs/{job}/stages")).await;
        let stage = stages["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|stage| stage["category"] == category)
            .unwrap();
        Uuid::parse_str(stage["id"].as_str().unwrap()).unwrap()
    }

    async fn card(&self, app: &AuthApp, application: Uuid) -> Value {
        self.get(app, &format!("/applications/{application}")).await
    }

    /// The owner as the audit trail records them through their key.
    fn actor(&self) -> Value {
        json!({
            "kind": "user", "id": self.owner.as_uuid(),
            "via": "mcp", "via_api_key_id": self.key_id,
        })
    }

    fn dossier(&self, candidate: CandidateId) -> Value {
        json!({ "business_unit_id": self.unit.as_uuid(), "candidate_id": candidate.as_uuid() })
    }

    fn movement(&self, application: Uuid, from: Uuid, to: Uuid, revision: &Value) -> Value {
        json!({
            "business_unit_id": self.unit.as_uuid(),
            "application_id": application,
            "from_stage_id": from,
            "to_stage_id": to,
            "expected_revision": revision,
        })
    }
}

async fn audit_rows(app: &AuthApp, action: &str) -> Vec<Value> {
    let marker = format!("\"{action}\"");
    testing::snapshot(&app.pool, "audit_logs")
        .await
        .iter()
        .filter(|row| row.contains(&marker))
        .map(|row| serde_json::from_str(row).unwrap())
        .collect()
}

async fn session_tool(router: &axum::Router, token: &str, arguments: Value) -> Value {
    let body = message(
        "tools/call",
        json!({ "name": DOSSIER, "arguments": arguments }),
    );
    let cookie = format!("__Host-talvoro_session={token}");
    let request = common::mcp::request(
        &[
            ("cookie", &cookie),
            ("origin", common::ORIGIN),
            ("content-type", "application/json"),
        ],
        body.to_string(),
    );
    let response = common::send(router, request).await;
    assert_eq!(response.status, 200, "{}", response.text);
    response.json()["result"].clone()
}

#[tokio::test]
async fn the_dossier_is_what_rest_reads_and_leaves_one_audit_row() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-dossier").await;
    let fixture = acme.application(&app, "ada@example.com").await;
    let candidate = fixture.candidate_id.as_uuid();
    let read = acme.get(&app, &format!("/candidates/{candidate}")).await;
    let applications = acme
        .get(&app, &format!("/candidates/{candidate}/applications"))
        .await;
    assert_eq!(audit_rows(&app, "candidate.dossier_read").await.len(), 0);

    let result = tool(&app, &acme.key, DOSSIER, acme.dossier(fixture.candidate_id)).await;

    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(
        result["structuredContent"],
        json!({ "candidate": read, "applications": applications, "shortlist_dossiers": null })
    );
    let rows = audit_rows(&app, "candidate.dossier_read").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        rows[0]["subject"],
        json!({ "kind": "candidate", "id": candidate })
    );
    assert_eq!(
        rows[0]["details"],
        json!({ "sections": ["candidate", "applications"] })
    );
    assert_eq!(rows[0]["actor"], acme.actor());
}

#[tokio::test]
async fn the_dossier_reads_the_candidate_and_the_applications_in_one_snapshot() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-snapshot").await;
    let fixture = acme.application(&app, "ada@example.com").await;
    let candidate = fixture.candidate_id.as_uuid();
    let before = acme
        .get(&app, &format!("/candidates/{candidate}/applications"))
        .await;
    // Stops the tool between its two reads: only the second one reads `applications`.
    let mut holder = testing::tenant_tx(&app.pool, acme.id).await;
    testing::execute_plain(
        &mut holder,
        "LOCK TABLE applications IN ACCESS EXCLUSIVE MODE",
    )
    .await;
    let pid = testing::backend_pid(&mut holder).await;

    let pool = app.pool.clone();
    let entry = NewAuditEntry {
        business_unit_id: Some(acme.unit),
        actor: Actor::System,
        subject: Subject::Candidate(fixture.candidate_id),
        event: AuditEvent::CandidateDossierRead {
            sections: Vec::new(),
        },
        trace_id: None,
        occurred_at: ats_core::ai::Clock::now(app.clock.as_ref()),
    };
    let change = async move {
        testing::until_waiters_on(&pool, pid, 1).await;
        testing::execute_plain(
            &mut holder,
            "UPDATE applications SET revision = revision + 1",
        )
        .await;
        // Neither another append nor a change of the unit the row points at fails the tool's.
        testing::execute_plain(&mut holder, "UPDATE business_units SET name = 'Renamed'").await;
        ats_core::repo::audit_logs::append(&mut holder, &entry)
            .await
            .unwrap();
        holder.commit().await.unwrap();
    };
    let arguments = acme.dossier(fixture.candidate_id);
    let (result, ()) = tokio::join!(tool(&app, &acme.key, DOSSIER, arguments), change);

    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(result["structuredContent"]["applications"], before);
    let after = acme
        .get(&app, &format!("/candidates/{candidate}/applications"))
        .await;
    assert_ne!(after, before, "the change committed");
    assert_eq!(audit_rows(&app, "candidate.dossier_read").await.len(), 2);
}

/// A masker like the Enterprise one for an external-client reviewer: only the name is visible.
#[derive(Debug)]
struct MaskEveryKey;

impl ats_core::extensions::pii::PiiMasker for MaskEveryKey {
    fn mask(
        &self,
        _viewer: ats_core::extensions::pii::Viewer<'_>,
        _business_unit: BusinessUnitId,
        field: ats_core::extensions::pii::PiiField,
        value: &str,
    ) -> ats_core::extensions::pii::FieldView {
        use ats_core::extensions::pii::{FieldView, PiiField};
        match field {
            PiiField::FullName => FieldView::Visible(value.to_owned()),
            _ => FieldView::Masked,
        }
    }
}

#[tokio::test]
async fn the_dossier_is_masked_as_rest_masks_it() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-masked").await;
    let fixture = acme.application(&app, "ada@example.com").await;
    let masked = app.router_with_masker(Arc::new(MaskEveryKey));
    let uri = acme.path(&format!("/candidates/{}", fixture.candidate_id.as_uuid()));
    let rest = call(&masked, "GET", &uri, &acme.session, None).await.json();
    assert_eq!(rest["email"], Value::Null);

    let result = session_tool(&masked, &acme.session, acme.dossier(fixture.candidate_id)).await;

    assert_eq!(result["structuredContent"]["candidate"], rest, "{result}");
    assert!(!result.to_string().contains("ada@example.com"), "{result}");
    assert!(!result.to_string().contains("+1415555"), "{result}");
}

#[tokio::test]
async fn a_caller_without_candidates_read_gets_no_dossier_and_leaves_no_row() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-interviewer").await;
    let fixture = acme.application(&app, "ada@example.com").await;
    let user = testing::insert_user(
        &app.pool,
        acme.id,
        "interviewer@example.com",
        OrgRole::Member,
        None,
    )
    .await;
    testing::insert_membership(
        &app.pool,
        acme.id,
        user,
        acme.unit,
        BusinessUnitRole::Interviewer,
    )
    .await;
    let session = session_for(&app.pool, acme.id, user).await;
    let body = message(
        "tools/call",
        json!({ "name": DOSSIER, "arguments": acme.dossier(fixture.candidate_id) }),
    );

    let result = with_session(&app, &session, &body).await.json()["result"].clone();

    assert_eq!(result["structuredContent"]["status"], 403, "{result}");
    assert_eq!(audit_rows(&app, "candidate.dossier_read").await.len(), 0);
}

#[tokio::test]
async fn a_move_answers_the_rest_application_and_the_rest_errors() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-move").await;
    let fixture = acme.application(&app, "ada@example.com").await;
    let (id, applied, interview) = (
        fixture.application_id,
        fixture.applied_stage_id,
        fixture.interview_stage_id,
    );
    let revision = acme.card(&app, id).await["revision"].clone();

    let same = acme.movement(id, applied, applied, &revision);
    let result = tool(&app, &acme.key, MOVE, same).await;
    assert_eq!(result["structuredContent"]["status"], 422, "{result}");

    let arguments = acme.movement(id, applied, interview, &revision);
    let result = tool(&app, &acme.key, MOVE, arguments.clone()).await;
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(result["structuredContent"], acme.card(&app, id).await);
    let moves = audit_rows(&app, "application.stage_moved").await;
    assert_eq!(moves.len(), 1, "{moves:?}");
    assert_eq!(moves[0]["actor"], acme.actor());

    let result = tool(&app, &acme.key, MOVE, arguments).await;
    let problem = &result["structuredContent"];
    assert_eq!(problem["status"], 409, "{result}");
    assert_eq!(
        problem["type"], "urn:talvoro:problem:stage-conflict",
        "{result}"
    );
    assert_eq!(problem["current_stage_id"], json!(interview), "{result}");
}

#[tokio::test]
async fn no_key_and_no_playground_call_moves_into_or_out_of_a_rejected_or_hired_stage() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-gated").await;
    for (number, category) in ["rejected", "hired"].into_iter().enumerate() {
        let fixture = acme
            .application(&app, &format!("ada{number}@example.com"))
            .await;
        let (id, job, applied, interview) = (
            fixture.application_id,
            fixture.job_id,
            fixture.applied_stage_id,
            fixture.interview_stage_id,
        );
        let target = acme.stage(&app, job, category).await;
        let revision = acme.card(&app, id).await["revision"].clone();
        let arguments = acme.movement(id, applied, target, &revision);
        for name in [None, Some("Talent pool")] {
            if let Some(name) = name {
                let uri = acme.path(&format!("/jobs/{job}/stages/{target}"));
                let body = json!({ "name": name });
                let response = call(&app.router, "PATCH", &uri, &acme.session, Some(body)).await;
                assert_eq!(response.status, 200, "{}", response.text);
            }
            let before = acme.card(&app, id).await;
            let body = message(
                "tools/call",
                json!({ "name": MOVE, "arguments": arguments }),
            );
            let session = with_session(&app, &acme.session, &body).await.json();
            for result in [
                tool(&app, &acme.key, MOVE, arguments.clone()).await,
                session["result"].clone(),
            ] {
                let problem = &result["structuredContent"];
                assert_eq!(problem["status"], 422, "{category} {result}");
                assert_eq!(problem["errors"][0]["pointer"], "/to_stage_id", "{result}");
                assert_eq!(problem["errors"][0]["code"], "gate-required", "{result}");
            }
            assert_eq!(acme.card(&app, id).await, before);
        }

        let uri = acme.path(&format!("/applications/{id}/move-stage"));
        let body = json!({
            "from_stage_id": applied, "to_stage_id": target, "expected_revision": revision,
        });
        let response = call(&app.router, "POST", &uri, &acme.session, Some(body)).await;
        assert_eq!(response.status, 200, "{category} {}", response.text);

        // Moving the application back out would undo that person's decision.
        let before = acme.card(&app, id).await;
        // A request that still names the active stage it left is stale, not refused at a gate.
        let stale = acme.movement(id, applied, interview, &before["revision"]);
        let result = tool(&app, &acme.key, MOVE, stale).await;
        let problem = &result["structuredContent"];
        assert_eq!(problem["status"], 409, "{category} {result}");
        assert_eq!(
            problem["type"], "urn:talvoro:problem:stage-conflict",
            "{result}"
        );
        assert_eq!(acme.card(&app, id).await, before);

        let arguments = acme.movement(id, target, applied, &before["revision"]);
        let body = message(
            "tools/call",
            json!({ "name": MOVE, "arguments": arguments }),
        );
        let session = with_session(&app, &acme.session, &body).await.json();
        for result in [
            tool(&app, &acme.key, MOVE, arguments.clone()).await,
            session["result"].clone(),
        ] {
            let problem = &result["structuredContent"];
            assert_eq!(problem["status"], 422, "{category} {result}");
            assert_eq!(
                problem["errors"][0]["pointer"], "/from_stage_id",
                "{result}"
            );
            assert_eq!(problem["errors"][0]["code"], "gate-required", "{result}");
        }
        assert_eq!(acme.card(&app, id).await, before);

        let body = json!({
            "from_stage_id": target, "to_stage_id": applied,
            "expected_revision": before["revision"],
        });
        let response = call(&app.router, "POST", &uri, &acme.session, Some(body)).await;
        assert_eq!(response.status, 200, "{category} {}", response.text);
    }
}

/// MCP spec §9 S3 item 6: foreign IDs in any argument answer an error and change no row.
#[test]
fn the_dossier_and_move_tools_reach_no_other_organization() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (app, acme, other, own, foreign) = runtime.block_on(async {
        let app = AuthApp::new().await;
        let acme = org(&app, "acme-walls").await;
        let other = org(&app, "other-walls").await;
        let own = acme.application(&app, "own@example.com").await;
        let foreign = other.application(&app, "foreign@example.com").await;
        // The first call records the key's use.
        tool(&app, &acme.key, DOSSIER, acme.dossier(own.candidate_id)).await;
        (app, acme, other, own, foreign)
    });
    let tables = [
        "candidates",
        "applications",
        "stage_transitions",
        "stage_automation_runs",
        "audit_logs",
    ];
    let snapshot = || {
        runtime.block_on(async {
            let mut all = Vec::new();
            for table in tables {
                all.extend(testing::snapshot(&app.pool, table).await);
            }
            all
        })
    };
    let before = snapshot();
    let units = [acme.unit.as_uuid(), other.unit.as_uuid()];
    let candidates = [own.candidate_id.as_uuid(), foreign.candidate_id.as_uuid()];
    let applications = [own.application_id, foreign.application_id];
    let from = [own.applied_stage_id, foreign.applied_stage_id];
    let to = [own.interview_stage_id, foreign.interview_stage_id];
    // Which of the five IDs are foreign: at least one.
    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig::with_cases(64));
    runner
        .run(&(any::<bool>(), 1..32usize), |(dossier, mask)| {
            let pick = |bit: usize| (mask >> bit) & 1;
            let (name, arguments) = if dossier {
                prop_assume!(mask & 3 != 0);
                (
                    DOSSIER,
                    json!({
                        "business_unit_id": units[pick(0)],
                        "candidate_id": candidates[pick(1)],
                    }),
                )
            } else {
                (
                    MOVE,
                    json!({
                        "business_unit_id": units[pick(0)],
                        "application_id": applications[pick(1)],
                        "from_stage_id": from[pick(2)],
                        "to_stage_id": to[pick(3)],
                        "expected_revision": 1 + pick(4) * 1000,
                    }),
                )
            };
            prop_assume!(dossier || mask & 0b1111 != 0);
            let result = runtime.block_on(tool(&app, &acme.key, name, arguments.clone()));
            prop_assert_eq!(&result["isError"], true, "{}", result);
            let status = result["structuredContent"]["status"].as_u64().unwrap_or(0);
            prop_assert!(
                [404, 409, 422].contains(&status),
                "{} {}",
                arguments,
                result
            );
            if pick(0) == 1 || pick(1) == 1 {
                prop_assert_eq!(status, 404, "{} {}", arguments, result);
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(snapshot(), before);
}
