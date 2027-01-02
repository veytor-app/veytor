//! The suspected spam cluster operations (analytics and spam spec §8.5 to §8.7).

mod common;

use ats_core::auth::{OrgRole, permissions::BusinessUnitRole};
use ats_core::ids::{BusinessUnitId, CandidateId, JobId, OrganizationId, UserId};
use ats_core::jobs::{JobStatus, testing as jobs_testing};
use ats_core::testing;
use serde_json::{Value, json};
use uuid::Uuid;

use common::{AuthApp, TestResponse, call, insert_spam_cluster};

struct World {
    app: AuthApp,
    org: OrganizationId,
    owner: UserId,
    unit: BusinessUnitId,
    scope: String,
    session: String,
    jobs: [String; 2],
}

/// An application as a reviewer saw it.
#[derive(Clone)]
struct Seen {
    candidate: CandidateId,
    id: Uuid,
    stage: String,
    revision: i64,
}

impl Seen {
    fn selection(&self) -> Value {
        json!({"application_id": self.id, "from_stage_id": self.stage,
               "expected_revision": self.revision})
    }
}

impl World {
    async fn new() -> Self {
        let app = AuthApp::new().await;
        let (org, unit) = testing::create_organization(&app.pool, "spam-clusters").await;
        let owner =
            testing::insert_user(&app.pool, org, "owner@example.com", OrgRole::Owner, None).await;
        let session = common::session_for(&app.pool, org, owner).await;
        let scope = format!("/v1/business-units/{unit}");
        let mut jobs = Vec::new();
        for title in ["Analyst", "Engineer"] {
            let job = call(
                &app.router,
                "POST",
                &format!("{scope}/jobs"),
                &session,
                Some(json!({"title": title})),
            )
            .await;
            assert_eq!(job.status, 201, "{}", job.text);
            let job = job.json()["id"].as_str().unwrap().to_owned();
            jobs_testing::set_job_status(
                &app.pool,
                JobId::from_uuid(Uuid::parse_str(&job).unwrap()),
                JobStatus::Open,
                common::start_time(),
            )
            .await;
            jobs.push(job);
        }
        Self {
            app,
            org,
            owner,
            unit,
            scope,
            session,
            jobs: jobs.try_into().unwrap(),
        }
    }

    async fn call(&self, method: &str, suffix: &str, body: Option<Value>) -> TestResponse {
        let uri = format!("{}{suffix}", self.scope);
        call(&self.app.router, method, &uri, &self.session, body).await
    }

    async fn apply(&self, job: usize, number: usize) -> Seen {
        let candidate = self
            .call(
                "POST",
                "/candidates",
                Some(json!({"full_name": format!("Candidate {number}"),
                            "email": format!("candidate-{number}@example.com")})),
            )
            .await;
        assert_eq!(candidate.status, 201, "{}", candidate.text);
        let id = candidate.json()["id"].as_str().unwrap().parse().unwrap();
        self.apply_for(job, CandidateId::from_uuid(id)).await
    }

    async fn apply_for(&self, job: usize, candidate: CandidateId) -> Seen {
        let response = self
            .call(
                "POST",
                &format!("/jobs/{}/applications", self.jobs[job]),
                Some(json!({"candidate_id": candidate.to_string()})),
            )
            .await;
        assert_eq!(response.status, 201, "{}", response.text);
        let body = response.json();
        Seen {
            candidate,
            id: body["id"].as_str().unwrap().parse().unwrap(),
            stage: body["stage_id"].as_str().unwrap().to_owned(),
            revision: body["revision"].as_i64().unwrap(),
        }
    }

    async fn stage(&self, job: usize, key: &str) -> String {
        let board = self
            .call("GET", &format!("/jobs/{}/pipeline", self.jobs[job]), None)
            .await;
        board.json()["stages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|column| column["stage"]["default_key"] == key)
            .unwrap()["stage"]["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn stage_of(&self, application: &Seen) -> String {
        let response = self
            .call("GET", &format!("/applications/{}", application.id), None)
            .await;
        response.json()["stage_id"].as_str().unwrap().to_owned()
    }

    async fn move_to(&self, application: &Seen, stage: &str) -> Seen {
        let response = self
            .call(
                "POST",
                &format!("/applications/{}/move-stage", application.id),
                Some(
                    json!({"from_stage_id": application.stage, "to_stage_id": stage,
                            "expected_revision": application.revision}),
                ),
            )
            .await;
        assert_eq!(response.status, 200, "{}", response.text);
        Seen {
            candidate: application.candidate,
            id: application.id,
            stage: stage.to_owned(),
            revision: response.json()["revision"].as_i64().unwrap(),
        }
    }

    async fn cluster(&self, members: &[&Seen]) -> Uuid {
        let ids: Vec<_> = members.iter().map(|member| member.id).collect();
        insert_spam_cluster(&self.app.pool, self.org, &ids).await
    }

    async fn review(&self, cluster: Uuid, revision: i32, reject: &[&Seen]) -> TestResponse {
        let decision = if reject.is_empty() {
            "dismiss"
        } else {
            "confirm_spam"
        };
        let reject: Vec<_> = reject.iter().map(|member| member.selection()).collect();
        self.call(
            "POST",
            &format!("/spam-clusters/{cluster}/review"),
            Some(json!({"decision": decision, "revision": revision, "reject": reject})),
        )
        .await
    }

    async fn queued(&self) -> usize {
        testing::pipeline::queued_stage_entry_jobs(&self.app.pool)
            .await
            .len()
    }

    /// Every rejection of job 0 sends the candidate an email.
    async fn email_on_rejection(&self) {
        let rejected = self.stage(0, "rejected").await;
        let response = self
            .call(
                "PATCH",
                &format!("/jobs/{}/stages/{rejected}", self.jobs[0]),
                Some(json!({"entry_automations": [
                    {"type": "send_candidate_email", "subject": "Result", "body": "No."}]})),
            )
            .await;
        assert_eq!(response.status, 200, "{}", response.text);
    }

    async fn rows(&self, query: &str, cluster: Uuid) -> Vec<Value> {
        let mut tx = self.app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(self.org.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        let sql = format!("SELECT to_jsonb(t) FROM ({query}) t");
        let rows = sqlx::query_scalar(&sql)
            .bind(cluster)
            .fetch_all(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        rows
    }

    async fn status(&self, cluster: Uuid) -> Value {
        self.rows(
            "SELECT status, revision FROM spam_clusters WHERE id = $1",
            cluster,
        )
        .await
        .remove(0)
    }
}

fn assert_problem(response: &TestResponse, status: u16, slug: &str) -> Value {
    assert_eq!(response.status.as_u16(), status, "{}", response.text);
    let body = response.json();
    assert_eq!(
        body["type"],
        format!("urn:talvoro:problem:{slug}"),
        "{body}"
    );
    body
}

fn ids(value: &Value) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = value
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap().parse().unwrap())
        .collect();
    ids.sort();
    ids
}

fn sorted(members: &[&Seen]) -> Vec<Uuid> {
    let mut ids: Vec<_> = members.iter().map(|member| member.id).collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn the_list_the_cluster_and_the_banner_show_members_without_their_content() {
    let world = World::new().await;
    let first = world.apply(0, 1).await;
    let second = world.apply(1, 2).await;
    let third = world.apply(0, 3).await;
    let older = world.cluster(&[&first, &second]).await;
    let newer = world.cluster(&[&third]).await;

    let page = world.call("GET", "/spam-clusters?limit=1", None).await;
    assert_eq!(page.status, 200, "{}", page.text);
    let page = page.json();
    let cursor = page["next_cursor"].as_str().unwrap();
    let rest = world
        .call(
            "GET",
            &format!("/spam-clusters?limit=1&cursor={cursor}"),
            None,
        )
        .await
        .json();
    assert!(rest["next_cursor"].is_null());
    let mut listed = [&page, &rest].map(|page| page["items"][0]["id"].clone());
    listed.sort_by_key(|id| id.to_string());
    let mut expected = [json!(older), json!(newer)];
    expected.sort_by_key(|id| id.to_string());
    assert_eq!(listed, expected);

    let second_job = world
        .call(
            "GET",
            &format!("/spam-clusters?job_id={}", world.jobs[1]),
            None,
        )
        .await
        .json();
    assert_eq!(second_job["items"].as_array().unwrap().len(), 1);
    let item = &second_job["items"][0];
    assert_eq!(item["id"], json!(older));
    assert_eq!(item["member_count"], 2);
    assert_eq!(item["job_count"], 2);
    assert_eq!(
        item["jobs"],
        json!([{"id": world.jobs[0], "title": "Analyst"},
               {"id": world.jobs[1], "title": "Engineer"}])
    );
    let confirmed = world
        .call("GET", "/spam-clusters?status=confirmed_spam", None)
        .await
        .json();
    assert_eq!(confirmed["items"], json!([]));

    let detail = world
        .call("GET", &format!("/spam-clusters/{older}?limit=1"), None)
        .await;
    assert_eq!(detail.status, 200, "{}", detail.text);
    let detail = detail.json();
    let member = &detail["members"][0];
    assert_eq!(member["application_id"], json!(first.id));
    assert_eq!(member["current_stage"]["id"], json!(first.stage));
    assert_eq!(member["current_stage"]["default_key"], "applied");
    assert_eq!(member["revision"], first.revision);
    assert_eq!(member["candidate"]["display_name"], "Candidate 1");
    assert_eq!(member["similarity"], 63);
    assert!(member["outcome"].is_null());
    assert!(!detail.to_string().contains("example.com"), "{detail}");
    let cursor = detail["next_cursor"].as_str().unwrap();
    let next = world
        .call(
            "GET",
            &format!("/spam-clusters/{older}?limit=1&cursor={cursor}"),
            None,
        )
        .await
        .json();
    assert_eq!(next["members"][0]["application_id"], json!(second.id));
    assert!(next["next_cursor"].is_null());

    let summary = world
        .call(
            "GET",
            &format!("/jobs/{}/spam-summary", world.jobs[0]),
            None,
        )
        .await;
    assert_eq!(
        summary.json(),
        json!({"open_clusters": 2, "applications_in_open_clusters": 2, "can_review": true})
    );
}

#[tokio::test]
async fn a_confirmation_rejects_the_selection_across_jobs_and_keeps_the_rest() {
    let world = World::new().await;
    world.email_on_rejection().await;
    let first = world.apply(0, 1).await;
    let second = world.apply(1, 2).await;
    let kept = world.apply(0, 3).await;
    let already = world.apply(0, 4).await;
    let rejected_stage = world.stage(0, "rejected").await;
    let already = world.move_to(&already, &rejected_stage).await;
    let cluster = world.cluster(&[&first, &second, &kept, &already]).await;
    let queued = world.queued().await;

    let response = world.review(cluster, 1, &[&first, &second, &already]).await;
    assert_eq!(response.status, 200, "{}", response.text);
    let body = response.json();
    assert_eq!(ids(&body["rejected"]), sorted(&[&first, &second, &already]));
    assert_eq!(ids(&body["kept"]), [kept.id]);
    assert_eq!(body["bulk_move_ids"].as_array().unwrap().len(), 2);
    assert_eq!(body["cluster"]["status"], "confirmed_spam");
    assert_eq!(body["cluster"]["revision"], 2);
    assert_eq!(world.stage_of(&first).await, rejected_stage);
    assert_eq!(
        world.stage_of(&second).await,
        world.stage(1, "rejected").await
    );
    assert_eq!(world.stage_of(&kept).await, kept.stage);
    // One stage-entry job for each member the review moved, none for the one already rejected.
    assert_eq!(world.queued().await, queued + 2);

    let members = world
        .rows(
            "SELECT application_id, outcome, confirmed_spam_evidence
             FROM spam_cluster_members WHERE cluster_id = $1",
            cluster,
        )
        .await;
    for member in members {
        let id: Uuid = member["application_id"].as_str().unwrap().parse().unwrap();
        let outcome = if id == kept.id { "kept" } else { "rejected" };
        assert_eq!(member["outcome"], outcome);
        assert_eq!(
            member["confirmed_spam_evidence"],
            id == first.id || id == second.id
        );
    }
    let reviews = world
        .rows(
            "SELECT decision, revision, rejected_count, kept_count
             FROM spam_cluster_reviews WHERE cluster_id = $1",
            cluster,
        )
        .await;
    assert_eq!(
        reviews,
        [
            json!({"decision": "confirm_spam", "revision": 1, "rejected_count": 3,
                "kept_count": 1})
        ]
    );
    let audits = world
        .rows(
            "SELECT actor ->> 'kind' AS actor FROM audit_logs
             WHERE action = 'spam_cluster.reviewed' AND details ->> 'cluster_id' = $1::text",
            cluster,
        )
        .await;
    assert_eq!(audits, [json!({"actor": "user"})]);

    let again = world.review(cluster, 2, &[]).await;
    assert_problem(&again, 409, "spam-cluster-reviewed");
}

#[tokio::test]
async fn shared_candidate_retains_activity_and_retention_from_the_latest_move() {
    let world = World::new().await;
    let lower = usize::from(world.jobs[0] > world.jobs[1]);
    let first = world.apply(lower, 1).await;
    let second = world.apply_for(1 - lower, first.candidate).await;
    let first = world
        .move_to(&first, &world.stage(lower, "screening").await)
        .await;
    let cluster = world.cluster(&[&first, &second]).await;
    let candidate = first.candidate.as_uuid();
    let before = world
        .rows(
            "SELECT extract(epoch FROM retention_until - last_activity_at) AS seconds
         FROM candidates WHERE id = $1",
            candidate,
        )
        .await;
    let response = world.review(cluster, 1, &[&first, &second]).await;
    assert_eq!(response.status, 200, "{}", response.text);
    // The clock stands still. The lower job's second move follows its first by one microsecond.
    let history = world
        .rows(
            "SELECT application_id, max(moved_at) AS moved_at FROM stage_transitions
         WHERE application_id IN (SELECT id FROM applications WHERE candidate_id = $1)
         GROUP BY job_id, application_id ORDER BY job_id, application_id",
            candidate,
        )
        .await;
    assert_eq!(history[0]["application_id"], first.id.to_string());
    assert!(history[0]["moved_at"].as_str() > history[1]["moved_at"].as_str());
    let after = world.rows(
        "SELECT last_activity_at, extract(epoch FROM retention_until - last_activity_at) AS seconds
         FROM candidates WHERE id = $1", candidate,
    ).await;
    assert_eq!(after[0]["last_activity_at"], history[0]["moved_at"]);
    assert_eq!(after[0]["seconds"], before[0]["seconds"]);
}

#[tokio::test]
async fn one_member_a_colleague_moved_refuses_the_whole_review() {
    let world = World::new().await;
    world.email_on_rejection().await;
    let untouched = world.apply(0, 1).await;
    let moved = world.apply(1, 2).await;
    let back_and_forth = world.apply(0, 3).await;
    let rejected = world.apply(1, 4).await;
    let selection = [&untouched, &moved, &back_and_forth, &rejected];
    let cluster = world.cluster(&selection).await;
    // A rejection since the page loaded is stale even though it needs no further move.
    let rejected_now = world
        .move_to(&rejected, &world.stage(1, "rejected").await)
        .await;
    let screening = world.stage(1, "screening").await;
    let now = world.move_to(&moved, &screening).await;
    // There and back again: the same stage, a higher revision.
    let interview = world.stage(0, "interview").await;
    let away = world.move_to(&back_and_forth, &interview).await;
    let home = world.move_to(&away, &back_and_forth.stage).await;
    let queued = world.queued().await;

    let response = world.review(cluster, 1, &selection).await;
    let body = assert_problem(&response, 409, "stage-conflict");
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 3, "{body}");
    for seen in [&now, &home, &rejected_now] {
        assert!(items.contains(&json!({"application_id": seen.id,
            "current_stage_id": seen.stage, "revision": seen.revision})));
    }
    assert_eq!(world.stage_of(&untouched).await, untouched.stage);
    assert_eq!(world.queued().await, queued);
    assert_eq!(
        world.status(cluster).await,
        json!({"status": "open", "revision": 1})
    );
}

#[tokio::test]
async fn a_member_joining_after_the_read_invalidates_the_review() {
    use ats_core::spam::detect::{self, DetectInput};

    async fn detect_copy(world: &World, number: usize, text: &str) {
        let member = world.apply(0, number).await;
        let document = Uuid::new_v4();
        let (org, unit, candidate, application) =
            (world.org, world.unit, member.candidate, member.id);
        testing::system_execute(&world.app.pool, &format!(
            "INSERT INTO candidate_documents (id, organization_id, business_unit_id,
                 candidate_id, kind, object_key, content_kind, size_bytes, sha256, created_at, channel)
             VALUES ('{document}', '{org}', '{unit}', '{candidate}', 'resume',
                 'orgs/{org}/resumes/{document}', 'pdf', 10, repeat('a', 64), now(), 'staff_upload')"
        )).await;
        testing::system_execute(
            &world.app.pool,
            &format!(
                "UPDATE applications SET resume_document_id = '{document}'
             WHERE organization_id = '{org}' AND id = '{application}'"
            ),
        )
        .await;
        testing::system_execute(&world.app.pool, &format!(
            "INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id,
                 document_id, status, extractor, parser_version, source_text,
                 source_text_sha256, parsed_profile_json, consent_grant_id, received_on, created_at)
             VALUES (gen_random_uuid(), '{org}', '{unit}', '{candidate}', '{document}',
                 'succeeded', 'pdf_text', 'rp1', '{text}',
                 sha256(convert_to('{text}', 'UTF8')), '{{}}', gen_random_uuid(), '2026-11-30', now())"
        )).await;
        detect::run(
            &world.app.pool,
            &testing::digest_keys(),
            DetectInput {
                organization_id: org.as_uuid(),
                business_unit_id: unit.as_uuid(),
                application_id: application,
            },
            common::start_time(),
            std::time::Duration::from_secs(5),
        )
        .await
        .unwrap();
    }

    let world = World::new().await;
    let text = (0..80)
        .map(|i| format!("skillx{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    for number in 1..=3 {
        detect_copy(&world, number, &text).await;
    }
    let list = world.call("GET", "/spam-clusters", None).await.json();
    let cluster = list["items"][0]["id"].as_str().unwrap();
    let detail = world
        .call("GET", &format!("/spam-clusters/{cluster}"), None)
        .await
        .json();
    assert_eq!(detail["cluster"]["member_count"], 3);
    detect_copy(&world, 4, &text).await;
    let member = &detail["members"][0];
    let revision = detail["cluster"]["revision"].as_i64().unwrap();
    let response = world
        .call(
            "POST",
            &format!("/spam-clusters/{cluster}/review"),
            Some(json!({"decision": "confirm_spam", "revision": revision,
            "reject": [{"application_id": member["application_id"],
                "from_stage_id": member["current_stage"]["id"],
                "expected_revision": member["revision"]}]})),
        )
        .await;
    assert_eq!(
        assert_problem(&response, 409, "spam-cluster-changed")["revision"],
        revision + 1
    );
    let updated = world
        .call("GET", &format!("/spam-clusters/{cluster}"), None)
        .await
        .json();
    assert_eq!(updated["cluster"]["member_count"], 4);
    assert_eq!(updated["cluster"]["status"], "open");
    assert_eq!(updated["members"][0]["revision"], member["revision"]);
    assert_eq!(
        updated["members"][0]["current_stage"],
        member["current_stage"]
    );
}

#[tokio::test]
async fn a_review_refuses_a_changed_cluster_a_stranger_and_a_wrong_selection() {
    let world = World::new().await;
    let member = world.apply(0, 1).await;
    let stranger = world.apply(0, 2).await;
    let cluster = world.cluster(&[&member]).await;

    let changed = world.review(cluster, 7, &[&member]).await;
    assert_eq!(
        assert_problem(&changed, 409, "spam-cluster-changed")["revision"],
        1
    );
    let outsider = world.review(cluster, 1, &[&member, &stranger]).await;
    assert_problem(&outsider, 422, "validation-failed");
    let twice = world.review(cluster, 1, &[&member, &member]).await;
    assert_problem(&twice, 422, "validation-failed");
    for (decision, reject) in [
        ("confirm_spam", json!([])),
        ("dismiss", json!([member.selection()])),
    ] {
        let response = world
            .call(
                "POST",
                &format!("/spam-clusters/{cluster}/review"),
                Some(json!({"decision": decision, "revision": 1, "reject": reject})),
            )
            .await;
        assert_problem(&response, 422, "validation-failed");
    }
    let unknown = world.review(Uuid::new_v4(), 1, &[]).await;
    assert_problem(&unknown, 404, "not-found");
    assert_eq!(world.stage_of(&member).await, member.stage);

    let dismissed = world.review(cluster, 1, &[]).await;
    assert_eq!(dismissed.status, 200, "{}", dismissed.text);
    let body = dismissed.json();
    assert_eq!(body["cluster"]["status"], "dismissed");
    assert_eq!(body["rejected"], json!([]));
    assert_eq!(ids(&body["kept"]), [member.id]);
    assert_eq!(body["bulk_move_ids"], json!([]));
    assert_eq!(world.stage_of(&member).await, member.stage);
}

#[tokio::test]
async fn members_beyond_the_loaded_page_stay_kept_and_more_than_100_move_at_once() {
    let world = World::new().await;
    let mut members = Vec::new();
    for number in 0..225 {
        members.push(world.apply(0, number).await);
    }
    let rejected = world.stage(0, "rejected").await;

    let paged: Vec<&Seen> = members[..120].iter().collect();
    let cluster = world.cluster(&paged).await;
    let page = world
        .call("GET", &format!("/spam-clusters/{cluster}?limit=100"), None)
        .await
        .json();
    let loaded: Vec<&Seen> = page["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|shown| {
            members
                .iter()
                .find(|member| shown["application_id"] == json!(member.id))
                .unwrap()
        })
        .collect();
    let body = world.review(cluster, 1, &loaded).await.json();
    assert_eq!(body["rejected"].as_array().unwrap().len(), 100);
    assert_eq!(body["kept"].as_array().unwrap().len(), 20);
    for id in ids(&body["kept"]) {
        let member = members.iter().find(|member| member.id == id).unwrap();
        assert_eq!(world.stage_of(member).await, member.stage);
    }

    let large: Vec<&Seen> = members[120..].iter().collect();
    let cluster = world.cluster(&large).await;
    let response = world.review(cluster, 1, &large).await;
    assert_eq!(response.status, 200, "{}", response.text);
    let body = response.json();
    assert_eq!(body["rejected"].as_array().unwrap().len(), 105);
    assert_eq!(body["bulk_move_ids"].as_array().unwrap().len(), 1);
    assert_eq!(world.stage_of(&members[224]).await, rejected);
}

#[tokio::test]
async fn a_held_member_is_rejected_without_a_run() {
    let world = World::new().await;
    world.email_on_rejection().await;
    let held = world.apply(0, 1).await;
    testing::system_execute(
        &world.app.pool,
        &format!(
            "UPDATE applications SET automations_held = true WHERE id = '{}'",
            held.id
        ),
    )
    .await;
    let cluster = world.cluster(&[&held]).await;
    let queued = world.queued().await;

    let response = world.review(cluster, 1, &[&held]).await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(world.queued().await, queued);
}

#[tokio::test]
async fn of_two_reviews_at_once_exactly_one_commits() {
    let world = World::new().await;
    let member = world.apply(0, 1).await;
    let cluster = world.cluster(&[&member]).await;

    let selected = [&member];
    let (confirmed, dismissed) = tokio::join!(
        world.review(cluster, 1, &selected),
        world.review(cluster, 1, &[])
    );
    let (won, lost) = if confirmed.status == 200 {
        (&confirmed, &dismissed)
    } else {
        (&dismissed, &confirmed)
    };
    assert_eq!(won.status, 200, "{}", won.text);
    assert_problem(lost, 409, "spam-cluster-reviewed");
    assert_eq!(world.status(cluster).await["revision"], 2);
}

#[tokio::test]
async fn only_a_person_with_spam_review_reaches_the_clusters() {
    let mut world = World::new().await;
    let member = world.apply(0, 1).await;
    let cluster = world.cluster(&[&member]).await;
    let key = call(
        &world.app.router,
        "POST",
        "/v1/api-keys",
        &world.session,
        Some(json!({"name": "Integration",
                    "grant": {"role": "recruiter", "business_unit_id": world.unit}})),
    )
    .await;
    assert_eq!(key.status, 201, "{}", key.text);
    let key = key.json()["key"].as_str().unwrap().to_owned();
    let manager = testing::insert_user(
        &world.app.pool,
        world.org,
        "manager@example.com",
        OrgRole::Member,
        None,
    )
    .await;
    testing::insert_membership(
        &world.app.pool,
        world.org,
        manager,
        world.unit,
        BusinessUnitRole::HiringManager,
    )
    .await;
    let manager = common::session_for(&world.app.pool, world.org, manager).await;

    let list = format!("{}/spam-clusters", world.scope);
    let one = format!("{list}/{cluster}");
    let review = format!("{one}/review");
    let body = json!({"decision": "dismiss", "revision": 1, "reject": []});
    for (method, uri, body) in [
        ("GET", &list, None),
        ("GET", &one, None),
        ("POST", &review, Some(&body)),
    ] {
        let mut request = common::session_request(method, uri, None, body);
        request
            .headers_mut()
            .insert("authorization", format!("Bearer {key}").parse().unwrap());
        let by_key = common::send(&world.app.router, request).await;
        assert_eq!(by_key.status, 403, "key {method} {uri}: {}", by_key.text);
        let by_manager = call(&world.app.router, method, uri, &manager, body.cloned()).await;
        assert_eq!(
            by_manager.status, 403,
            "manager {method} {uri}: {}",
            by_manager.text
        );
    }
    assert_eq!(world.status(cluster).await["status"], "open");

    // The banner needs `applications.manage`, and says whether the caller may review.
    let summary = format!("{}/jobs/{}/spam-summary", world.scope, world.jobs[0]);
    let seen = call(&world.app.router, "GET", &summary, &manager, None).await;
    assert_eq!(seen.json()["can_review"], false, "{}", seen.text);
    // A license makes reviewer memberships active: without one the unit does not exist for them.
    world.app.license_white_label();
    let client = testing::insert_user(
        &world.app.pool,
        world.org,
        "client@example.com",
        OrgRole::Member,
        None,
    )
    .await;
    testing::insert_membership(
        &world.app.pool,
        world.org,
        client,
        world.unit,
        BusinessUnitRole::ClientReviewer,
    )
    .await;
    let client = common::session_for(&world.app.pool, world.org, client).await;
    let hidden = call(&world.app.router, "GET", &summary, &client, None).await;
    assert_problem(&hidden, 403, "forbidden");
}

#[tokio::test]
async fn a_review_of_a_cluster_merged_away_is_not_found() {
    let world = World::new().await;
    let first = world.apply(0, 1).await;
    let second = world.apply(0, 2).await;
    let absorbed = world.cluster(&[&first]).await;
    let absorbing = world.cluster(&[&second]).await;
    let org = world.org;
    for statement in [
        format!("UPDATE spam_cluster_members SET cluster_id = '{absorbing}' WHERE organization_id = '{org}' AND cluster_id = '{absorbed}'"),
        format!(
            "UPDATE spam_clusters SET status = 'merged', is_open = false, merged_into_id = '{absorbing}',
                member_count = 0, candidate_count = 0, job_count = 0, revision = revision + 1
             WHERE organization_id = '{org}' AND id = '{absorbed}'"
        ),
    ] {
        testing::system_execute(&world.app.pool, &statement).await;
    }

    let response = world.review(absorbed, 1, &[&first]).await;
    assert_problem(&response, 404, "not-found");
    assert_eq!(world.stage_of(&first).await, first.stage);
}

/// Hold the first writer's transaction open until the other actually waits on it.
/// Both selected applications belong to different jobs, so a partial move would be visible.
#[tokio::test]
async fn erasure_and_review_serialize_in_both_commit_orders() {
    use ats_core::ids::{ApplicationId, PipelineStageId, SpamClusterId};
    use ats_core::privacy::erasure::{Erasure, Requester};
    use ats_core::privacy::registry::CandidateRef;
    use ats_core::spam::model::ReviewDecision;
    use ats_core::spam::review::{self, Review, Selection};

    for erase_first in [true, false] {
        for selected_count in 0..=2 {
            let world = World::new().await;
            let pool = &world.app.pool;
            let erased = world.apply(0, 1).await;
            let survivor = world.apply(1, 2).await;
            let members = [&survivor, &erased];
            let selected = &members[..selected_count];
            let cluster = world.cluster(&members).await;
            let reference = CandidateRef {
                business_unit_id: world.unit,
                candidate_id: erased.candidate,
                // The US unit has a one-year hold after the last activity.
                at: common::start_time() + jiff::SignedDuration::from_hours(24 * 366),
            };
            let erasure = Erasure::new(pool.clone(), testing::digest_keys());
            let queue = testing::pipeline::stage_entry_queue(pool).await;
            let input = Review {
                cluster: SpamClusterId::from_uuid(cluster),
                decision: if selected.is_empty() {
                    ReviewDecision::Dismiss
                } else {
                    ReviewDecision::ConfirmSpam
                },
                revision: 1,
                reject: selected
                    .iter()
                    .map(|member| Selection {
                        application: ApplicationId::from_uuid(member.id),
                        from_stage: PipelineStageId::from_uuid(member.stage.parse().unwrap()),
                        expected_revision: member.revision,
                    })
                    .collect(),
                reviewed_by: world.owner,
                trace_id: None,
                at: common::start_time(),
            };
            let mut first = testing::tenant_tx(pool, world.org).await;
            let pid = testing::backend_pid(&mut first).await;
            if erase_first {
                erasure
                    .erase(&mut first, &reference, Requester::Staff(world.owner), None)
                    .await
                    .unwrap();
                let reviewing = world.review(cluster, 1, selected);
                tokio::pin!(reviewing);
                tokio::select! {
                    response = &mut reviewing => panic!("review answered before erasure committed: {}", response.text),
                    () = testing::until_someone_waits_on(pool, pid) => {}
                }
                first.commit().await.unwrap();
                let refused = reviewing.await;
                assert_problem(&refused, 409, "spam-cluster-changed");
                assert_eq!(world.stage_of(&survivor).await, survivor.stage);
            } else {
                let reviewed = review::review(&mut first, world.unit, input, &queue)
                    .await
                    .unwrap();
                assert_eq!(reviewed.bulk_move_ids.len(), selected_count);
                let mut second = testing::tenant_tx(pool, world.org).await;
                {
                    let erasing =
                        erasure.erase(&mut second, &reference, Requester::Staff(world.owner), None);
                    tokio::pin!(erasing);
                    tokio::select! {
                        result = &mut erasing => panic!("erasure answered before review committed: {}", result.is_ok()),
                        () = testing::until_someone_waits_on(pool, pid) => {}
                    }
                    first.commit().await.unwrap();
                    erasing.await.unwrap();
                }
                second.commit().await.unwrap();
                assert_eq!(
                    world.stage_of(&survivor).await,
                    if selected.is_empty() {
                        survivor.stage.clone()
                    } else {
                        world.stage(1, "rejected").await
                    }
                );
            }
            let totals = world.rows(
            "SELECT status, revision, member_count, candidate_count, job_count FROM spam_clusters WHERE id = $1",
            cluster,
        ).await;
            let status = if erase_first {
                "open"
            } else if selected.is_empty() {
                "dismissed"
            } else {
                "confirmed_spam"
            };
            let revision = if erase_first { 2 } else { 3 };
            assert_eq!(
                totals,
                [json!({"status": status, "revision": revision,
            "member_count": 1, "candidate_count": 1, "job_count": 1})]
            );
            let remaining = world
            .rows(
                "SELECT application_id, outcome FROM spam_cluster_members WHERE cluster_id = $1",
                cluster,
            )
            .await;
            let outcome = if erase_first {
                None
            } else if selected.is_empty() {
                Some("kept")
            } else {
                Some("rejected")
            };
            assert_eq!(
                remaining,
                [json!({"application_id": survivor.id, "outcome": outcome})]
            );
            let reviews = world
                .rows(
                    "SELECT decision FROM spam_cluster_reviews WHERE cluster_id = $1",
                    cluster,
                )
                .await;
            assert_eq!(reviews.len(), usize::from(!erase_first));
        }
    }
}
