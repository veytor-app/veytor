//! Confirmation and stop of an import through REST (migration importer spec §7.6).

mod common;

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::ids::{BusinessUnitId, ImportBatchId, OrganizationId, UserId};
use ats_core::imports::Target;
use ats_core::imports::model::Mapping;
use ats_core::testing;
use serde_json::{Value, json};

use common::imports::{Preview, previewed};
use common::{AuthApp, TestResponse, call, session_for, start_time};

struct World {
    app: AuthApp,
    org: OrganizationId,
    unit: BusinessUnitId,
    owner: UserId,
    session: String,
}

impl World {
    async fn new() -> Self {
        let app = AuthApp::new().await;
        let (org, unit) = testing::create_organization(&app.pool, "importer").await;
        let owner = testing::insert_user(
            &app.pool,
            org,
            "owner@importer.example",
            OrgRole::Owner,
            None,
        )
        .await;
        let session = session_for(&app.pool, org, owner).await;
        Self {
            app,
            org,
            unit,
            owner,
            session,
        }
    }

    async fn batch(&self, file: u8, email: &str) -> ImportBatchId {
        let mapping = Mapping {
            fields: [(Target::FullName, 0), (Target::Email, 1)]
                .into_iter()
                .collect(),
            ..Mapping::default()
        };
        let preview = Preview {
            org: self.org,
            unit: self.unit,
            by: self.owner,
            at: start_time(),
            mapping: &mapping,
            file,
        };
        let rows = [vec!["Ada Example".to_owned(), email.to_owned()]];
        previewed(&self.app.pool, preview, &rows).await.0
    }

    async fn post(&self, session: &str, id: ImportBatchId, op: &str, body: Value) -> TestResponse {
        let uri = format!("/v1/business-units/{}/imports/{id}/{op}", self.unit);
        let body = (!body.is_null()).then_some(body);
        call(&self.app.router, "POST", &uri, session, body).await
    }

    async fn confirm(&self, id: ImportBatchId, body: Value) -> TestResponse {
        self.post(&self.session, id, "commit", body).await
    }
}

fn confirmation() -> Value {
    json!({ "expected_preview_revision": 1, "confirmation_version": 1 })
}

fn assert_problem(response: &TestResponse, status: u16, slug: &str) -> Value {
    assert_eq!(response.status, status, "{}", response.text);
    let body = response.json();
    assert_eq!(
        body["type"],
        format!("urn:talvoro:problem:{slug}"),
        "{body}"
    );
    body
}

#[tokio::test]
async fn a_confirmed_preview_commits_once_per_unit_and_can_be_stopped() {
    let world = World::new().await;
    let first = world.batch(1, "first@example.test").await;
    let second = world.batch(2, "second@example.test").await;

    for body in [
        json!({ "expected_preview_revision": 1 }),
        json!({ "expected_preview_revision": 1, "confirmation_version": 0 }),
    ] {
        let refused = world.confirm(first, body).await;
        let problem = assert_problem(&refused, 422, "validation-failed");
        assert_eq!(problem["errors"][0]["code"], "import.confirmation_required");
    }
    let stale = json!({ "expected_preview_revision": 2, "confirmation_version": 1 });
    assert_problem(
        &world.confirm(first, stale).await,
        409,
        "import-state-conflict",
    );

    let started = world.confirm(first, confirmation()).await;
    assert_eq!(started.status, 202, "{}", started.text);
    assert_eq!(started.json()["status"], "committing");
    assert_eq!(started.headers["cache-control"], "private, no-store");
    let queued: Option<String> = testing::system_scalar(
        &world.app.pool,
        "SELECT count(*)::text FROM underway.task WHERE task_queue_name = 'imports.commit'",
    )
    .await;
    assert_eq!(queued.as_deref(), Some("1"));

    assert_problem(
        &world.confirm(first, confirmation()).await,
        409,
        "import-state-conflict",
    );
    let busy = world.confirm(second, confirmation()).await;
    let problem = assert_problem(&busy, 409, "import-in-progress");
    assert_eq!(problem["import_id"], first.to_string());

    let stopped = world
        .post(&world.session, first, "cancel", Value::Null)
        .await;
    assert_eq!(stopped.status, 200, "{}", stopped.text);
    assert_eq!(stopped.json()["status"], "committing");
}

#[tokio::test]
async fn a_hiring_manager_confirms_nothing_and_an_unknown_batch_is_not_found() {
    let world = World::new().await;
    let id = world.batch(1, "first@example.test").await;
    let manager = testing::insert_user(
        &world.app.pool,
        world.org,
        "manager@importer.example",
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
    let manager = session_for(&world.app.pool, world.org, manager).await;

    let refused = world.post(&manager, id, "commit", confirmation()).await;
    assert_problem(&refused, 403, "forbidden");
    let unknown = world.confirm(ImportBatchId::new(), confirmation()).await;
    assert_problem(&unknown, 404, "not-found");
}

#[tokio::test]
async fn another_organization_or_unit_commits_no_import() {
    let world = World::new().await;
    let id = world.batch(1, "first@example.test").await;
    let row = format!("SELECT b::text FROM import_batches b WHERE id = '{id}'");
    let before: Option<String> = testing::system_scalar(&world.app.pool, &row).await;
    assert!(before.is_some());

    let (other, their_unit) = testing::create_organization(&world.app.pool, "globex").await;
    let them = testing::insert_user(
        &world.app.pool,
        other,
        "owner@globex.example",
        OrgRole::Owner,
        None,
    )
    .await;
    let theirs = session_for(&world.app.pool, other, them).await;
    let second = testing::create_business_unit(&world.app.pool, world.org, "Second").await;

    for (unit, session) in [
        (world.unit, &theirs),
        (their_unit, &theirs),
        (second, &world.session),
    ] {
        let uri = format!("/v1/business-units/{unit}/imports/{id}/commit");
        let body = Some(confirmation());
        let response = call(&world.app.router, "POST", &uri, session, body).await;
        assert_problem(&response, 404, "not-found");
    }
    let after: Option<String> = testing::system_scalar(&world.app.pool, &row).await;
    assert_eq!(before, after);
}
