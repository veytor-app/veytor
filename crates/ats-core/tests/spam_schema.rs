//! The spam tables (analytics and spam spec §5, ADR 0021 A3): the constraints that keep a
//! member's copy of its cluster's status true and an application in one open cluster, and the
//! reads of the review pages.

use ats_core::auth::OrgRole;
use ats_core::db;
use ats_core::ids::{
    ApplicationId, BusinessUnitId, CandidateId, JobId, OrganizationId, SpamClusterId, UserId,
};
use ats_core::repo::spam_clusters;
use ats_core::spam::model::ClusterStatus;
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use sqlx::PgPool;
use uuid::Uuid;

struct World {
    _database: TestDatabase,
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    application: ApplicationId,
    job: JobId,
    candidate: CandidateId,
}

fn now() -> Timestamp {
    "2026-12-01T10:00:00Z".parse().unwrap()
}

impl World {
    async fn new() -> Self {
        let database = TestDatabase::create().await;
        let pool = db::connect(&database.settings()).await.unwrap();
        db::migrate(&pool).await.unwrap();
        let (org, unit) = testing::create_organization(&pool, "acme").await;
        let user = testing::insert_user(&pool, org, "owner@acme.test", OrgRole::Owner, None).await;
        let candidate =
            testing::insert_candidate(&pool, org, unit, user, "Ada Example", "a@acme.test", now())
                .await;
        let fixture = testing::pipeline::insert_application(
            &pool,
            org,
            unit,
            candidate,
            UserId::new(),
            now(),
        )
        .await;
        Self {
            _database: database,
            pool,
            org,
            unit,
            application: ApplicationId::from_uuid(fixture.application_id),
            job: JobId::from_uuid(fixture.job_id),
            candidate,
        }
    }

    /// Runs `statement` with the organization, the unit, and `id` bound.
    async fn run(&self, statement: &str, id: Uuid) -> Result<(), String> {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        testing::try_execute(&mut tx, statement, self.org.as_uuid(), id).await?;
        tx.commit().await.unwrap();
        Ok(())
    }

    /// An open cluster holding the application.
    async fn cluster(&self) -> Result<SpamClusterId, String> {
        let id = SpamClusterId::new();
        let unit = self.unit;
        self.run(
            &format!(
                "INSERT INTO spam_clusters (id, organization_id, business_unit_id, status,
                     is_open, reasons, revision, member_count, candidate_count, job_count,
                     first_member_at, last_member_at, created_at, updated_at)
                 VALUES ($2, $1, '{unit}', 'open', true, ARRAY['network_burst'], 1, 1, 1, 1,
                     now(), now(), now(), now())"
            ),
            id.as_uuid(),
        )
        .await?;
        Ok(id)
    }

    async fn join(&self, cluster: SpamClusterId) -> Result<(), String> {
        let (unit, job, candidate, application) =
            (self.unit, self.job, self.candidate, self.application);
        self.run(
            &format!(
                "INSERT INTO spam_cluster_members (cluster_id, organization_id, business_unit_id,
                     application_id, candidate_id, job_id, cluster_open, reasons, added_at)
                 VALUES ($2, $1, '{unit}', '{application}', '{candidate}', '{job}', true,
                     ARRAY['network_burst'], now())"
            ),
            cluster.as_uuid(),
        )
        .await
    }
}

#[tokio::test]
async fn an_application_is_in_at_most_one_open_cluster() {
    let world = World::new().await;
    let first = world.cluster().await.unwrap();
    world.join(first).await.unwrap();
    let second = world.cluster().await.unwrap();

    let refused = world.join(second).await.unwrap_err();
    assert!(refused.starts_with("23505"), "{refused}");

    // A closed cluster releases it: the status change cascades to the member's copy.
    world
        .run(
            "UPDATE spam_clusters SET status = 'merged', is_open = false, merged_into_id = id
             WHERE organization_id = $1 AND id = $2",
            first.as_uuid(),
        )
        .await
        .unwrap();
    world.join(second).await.unwrap();
}

#[tokio::test]
async fn the_checks_refuse_a_status_that_disagrees_with_its_columns() {
    let world = World::new().await;
    let cluster = world.cluster().await.unwrap();
    for change in [
        "is_open = false",
        "status = 'dismissed', is_open = false",
        "status = 'merged', is_open = false",
        "reasons = '{}'",
        "reasons = ARRAY['other']",
        "revision = 0",
        "member_count = 501",
    ] {
        let refused = world
            .run(
                &format!(
                    "UPDATE spam_clusters SET {change} WHERE organization_id = $1 AND id = $2"
                ),
                cluster.as_uuid(),
            )
            .await
            .unwrap_err();
        assert!(refused.starts_with("23514"), "{change}: {refused}");
    }
}

#[tokio::test]
async fn a_band_that_disagrees_with_its_fingerprint_is_refused() {
    let world = World::new().await;
    let (unit, candidate, application) = (world.unit, world.candidate, world.application);
    let refused = world
        .run(
            &format!(
                "INSERT INTO resume_fingerprints (id, organization_id, business_unit_id,
                     application_id, candidate_id, document_id, simhash, band_0, band_1, band_2,
                     band_3, detector_version, created_at)
                 VALUES ($2, $1, '{unit}', '{application}', '{candidate}', $2, -1, 65535, 65535,
                     65535, 0, 1, now())"
            ),
            Uuid::new_v4(),
        )
        .await
        .unwrap_err();
    assert!(refused.starts_with("23514"), "{refused}");
}

#[tokio::test]
async fn the_reads_show_a_cluster_and_its_member_to_their_unit_only() {
    let world = World::new().await;
    let cluster = world.cluster().await.unwrap();
    world.join(cluster).await.unwrap();

    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let open = ClusterStatus::Open;
    let listed = spam_clusters::list(&mut tx, world.unit, open, Some(world.job), None, 10)
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, cluster.as_uuid());
    let after = Some((
        Timestamp::from_microsecond(listed[0].last_member_at).unwrap(),
        cluster,
    ));
    assert_eq!(
        spam_clusters::list(&mut tx, world.unit, open, None, after, 10)
            .await
            .unwrap(),
        []
    );
    assert_eq!(
        spam_clusters::get(&mut tx, world.unit, cluster)
            .await
            .unwrap(),
        Some(listed[0].clone())
    );
    assert!(
        spam_clusters::lock(&mut tx, world.unit, cluster)
            .await
            .unwrap()
            .is_some()
    );
    let jobs = spam_clusters::jobs(&mut tx, world.unit, &[cluster])
        .await
        .unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].job_id, world.job.as_uuid());
    let members = spam_clusters::members(&mut tx, world.unit, cluster, None, 10)
        .await
        .unwrap();
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].candidate_name.as_deref(), Some("Ada Example"));
    let summary = spam_clusters::job_summary(&mut tx, world.unit, world.job)
        .await
        .unwrap();
    assert_eq!(
        (summary.open_clusters, summary.applications_in_open_clusters),
        (1, 1)
    );

    let (other, other_unit) = testing::create_organization(&world.pool, "globex").await;
    let mut theirs = testing::tenant_tx(&world.pool, other).await;
    for unit in [world.unit, other_unit] {
        assert_eq!(
            spam_clusters::get(&mut theirs, unit, cluster)
                .await
                .unwrap(),
            None
        );
    }

    let elsewhere = BusinessUnitId::new();
    assert_eq!(
        spam_clusters::get(&mut tx, elsewhere, cluster)
            .await
            .unwrap(),
        None
    );
}
