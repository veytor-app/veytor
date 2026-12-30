//! Staff invitation checks through the guarded send service.

use std::time::Duration;

use ats_core::assessments::{
    jobs::Producer,
    staff::{SendSettings, Staff, StaffError},
    templates::{self, TemplateError, TemplateInput, TemplateKind},
};
use ats_core::country_packs::CountryCode;
use ats_core::ids::{AssessmentTemplateId, BusinessUnitId, OrganizationId, UserId};
use ats_core::jobs::JobLanguage;
use ats_core::repo::candidates::CreatedBy;
use ats_core::testing::{self, TestDatabase, pipeline::insert_application};
use ats_core::{db, tenancy::TenantTx};
use sqlx::PgPool;
use uuid::Uuid;

struct Fixture {
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    actor: UserId,
    application: Uuid,
    template: AssessmentTemplateId,
    queue: Producer,
    _database: TestDatabase,
}

impl Fixture {
    async fn new() -> Self {
        let database = TestDatabase::create().await;
        let pool = db::connect(&database.settings()).await.unwrap();
        db::migrate(&pool).await.unwrap();
        let (org, unit) = testing::create_organization(&pool, "assessment-staff").await;
        let actor = UserId::new();
        let at = "2026-01-01T00:00:00Z".parse().unwrap();
        let candidate = testing::insert_candidate(
            &pool,
            org,
            unit,
            actor,
            "Example Candidate",
            "first@example.test",
            at,
        )
        .await;
        let application = insert_application(&pool, org, unit, candidate, actor, at).await;
        let mut tx = testing::tenant_tx(&pool, org).await;
        testing::execute_plain(&mut tx, &format!(
            "UPDATE jobs SET location_country_code = 'BR' WHERE organization_id = '{org}' AND id = '{}'",
            application.job_id
        )).await;
        testing::execute_plain(&mut tx, &format!(
            "UPDATE business_units SET country_code = 'BR' WHERE organization_id = '{org}' AND id = '{unit}'"
        )).await;
        let template = templates::create(
            &mut tx,
            unit,
            CountryCode::parse("BR").unwrap(),
            TemplateKind::Disc,
            TemplateInput {
                title: "Applicants 30 or younger".into(),
                language: JobLanguage::EnUs,
                instructions: "Choose the closest answer.".into(),
                time_limit_minutes: None,
                questions: vec![],
            },
            CreatedBy::User(actor),
            at,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let queue = Producer::build(pool.clone()).await.unwrap();
        Self {
            pool,
            org,
            unit,
            actor,
            application: application.application_id,
            template: template.id,
            queue,
            _database: database,
        }
    }

    async fn transaction(&self) -> TenantTx {
        testing::guarded_tenant_tx(&self.pool, self.org, Duration::from_secs(10)).await
    }

    async fn send(&self, tx: &mut TenantTx) -> Result<(), StaffError> {
        Staff {
            unit: self.unit,
            principal: CreatedBy::User(self.actor),
            trace_id: None,
            queue: &self.queue,
        }
        .send(
            tx,
            self.application,
            SendSettings {
                template: self.template,
                time_limit_minutes: None,
                passing_score: None,
                advance_to_stage_id: None,
                expires_in_days: None,
            },
        )
        .await
        .map(|_| ())
    }

    async fn change_country(&self, tx: &mut TenantTx) {
        testing::execute_plain(tx, &format!(
            "UPDATE business_units SET country_code = 'US' WHERE organization_id = '{}' AND id = '{}'",
            self.org, self.unit
        )).await;
    }
}

#[tokio::test]
async fn country_change_first_blocks_send_without_issuance() {
    let fixture = std::sync::Arc::new(Fixture::new().await);
    let mut update = fixture.transaction().await;
    let pid = testing::backend_pid(&mut update).await;
    fixture.change_country(&mut update).await;
    let sender = fixture.clone();
    let mut task = tokio::spawn(async move {
        let mut tx = sender.transaction().await;
        let result = sender.send(&mut tx).await;
        tx.commit().await.unwrap();
        result
    });
    testing::until_waiters_on_or_done(&fixture.pool, pid, 1, &mut task).await;
    update.commit().await.unwrap();
    assert!(matches!(
        task.await.unwrap(),
        Err(StaffError::Template(TemplateError::Blocked(_)))
    ));
    let mut tx = fixture.transaction().await;
    assert_eq!(
        testing::count_rows(&mut tx, "assessment_submissions").await,
        0
    );
    assert_eq!(testing::count_rows(&mut tx, "audit_logs").await, 0);
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM underway.task")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(queued, 0);
}

#[tokio::test]
async fn send_first_holds_the_unit_country_until_commit() {
    let fixture = std::sync::Arc::new(Fixture::new().await);
    let mut send = fixture.transaction().await;
    let pid = testing::backend_pid(&mut send).await;
    fixture.send(&mut send).await.unwrap();
    let editor = fixture.clone();
    let mut task = tokio::spawn(async move {
        let mut tx = editor.transaction().await;
        editor.change_country(&mut tx).await;
        tx.commit().await.unwrap();
    });
    testing::until_waiters_on_or_done(&fixture.pool, pid, 1, &mut task).await;
    send.commit().await.unwrap();
    task.await.unwrap();
    let mut tx = fixture.transaction().await;
    assert_eq!(
        testing::count_rows(&mut tx, "assessment_submissions").await,
        1
    );
    assert_eq!(testing::count_rows(&mut tx, "audit_logs").await, 1);
}
