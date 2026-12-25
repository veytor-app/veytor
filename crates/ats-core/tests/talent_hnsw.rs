//! The dedicated vector indexes of the talent pool (ADR 0012 section 2): registration, the cap per
//! organization and the executor's lifecycle, with the deployment guide's role split: the executor
//! connects as the index role. What the role is refused is in `talent_schema.rs`.

mod index_role;

use std::sync::Arc;

use ats_core::ai::{ManualClock, ProviderKind};
use ats_core::auth::OrgRole;
use ats_core::country_packs::Purpose;
use ats_core::db;
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId, TalentHnswIndexId, UserId};
use ats_core::privacy::consents::ConsentAction;
use ats_core::secret::Secret;
use ats_core::talent::EmbeddingConfiguration;
use ats_core::talent::hnsw::{self, IndexExecutor, IndexPolicy, index_name};
use ats_core::testing::ai_feature::append_consent;
use ats_core::testing::{self, TestDatabase};
use index_role::IndexRole;
use jiff::{SignedDuration, Timestamp};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

/// Registered above 4 eligible embeddings, dropped below 2.
const POLICY: IndexPolicy = IndexPolicy {
    exact_scan_limit: 4,
    max_per_org: 5,
};

fn start() -> Timestamp {
    "2026-07-28T10:00:00Z".parse().expect("a timestamp")
}

fn configuration(model: &str) -> EmbeddingConfiguration {
    EmbeddingConfiguration {
        provider: ProviderKind::OpenAiCompatible,
        model: model.to_owned(),
        endpoint: None,
        account_generation: None,
    }
}

struct World {
    database: TestDatabase,
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    user: UserId,
    role: IndexRole,
}

struct Member {
    unit: BusinessUnitId,
    candidate: CandidateId,
}

async fn world() -> World {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let (org, unit) = testing::create_organization(&pool, "acme").await;
    let user = testing::insert_user(&pool, org, "owner@acme.test", OrgRole::Owner, None).await;
    let role = IndexRole::create(&pool).await;
    role.adopt(&pool).await;
    World {
        database,
        pool,
        org,
        unit,
        user,
        role,
    }
}

impl World {
    /// Roles outlive the test database.
    async fn close(self) {
        self.role.drop(&self.pool).await;
    }

    async fn raw(&self) -> Transaction<'static, Postgres> {
        let mut tx = self.pool.begin().await.expect("begin");
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .expect("system access");
        tx
    }

    /// Candidates of `unit` who hold both grants and have a 768-dimension embedding.
    async fn members(&self, unit: BusinessUnitId, model: &str, count: usize) -> Vec<Member> {
        let mut members = Vec::new();
        for _ in 0..count {
            let email = format!("{}@example.test", Uuid::new_v4().simple());
            let candidate = testing::insert_candidate(
                &self.pool,
                self.org,
                unit,
                self.user,
                "Example Candidate",
                &email,
                start(),
            )
            .await;
            let member = Member { unit, candidate };
            let scoring = self
                .consent(&member, Purpose::AiScoring, ConsentAction::Granted, 1)
                .await;
            let pool_grant = self
                .consent(&member, Purpose::TalentPool, ConsentAction::Granted, 2)
                .await;
            self.embed(&member, model, scoring, pool_grant).await;
            members.push(member);
        }
        members
    }

    async fn consent(
        &self,
        member: &Member,
        purpose: Purpose,
        action: ConsentAction,
        second: i64,
    ) -> Uuid {
        append_consent(
            &self.pool,
            self.org,
            member.unit,
            member.candidate,
            purpose,
            action,
            1,
            (purpose == Purpose::TalentPool)
                .then(|| start() + SignedDuration::from_hours(24 * 365)),
            start() + SignedDuration::from_secs(second),
        )
        .await
        .id
        .as_uuid()
    }

    async fn withdraw(&self, member: &Member) {
        self.consent(member, Purpose::TalentPool, ConsentAction::Withdrawn, 3)
            .await;
    }

    async fn embed(&self, member: &Member, model: &str, scoring: Uuid, pool_grant: Uuid) {
        let digest = configuration(model).digest(768);
        let [document, parse, profile] = [(); 3].map(|()| Uuid::new_v4());
        let mut tx = self.raw().await;
        for sql in [
            "INSERT INTO candidate_documents (id, organization_id, business_unit_id,
                 candidate_id, kind, object_key, content_kind, size_bytes, sha256, created_at)
             VALUES ($4, $1, $2, $3, 'resume', 'key/' || $4::uuid, 'pdf', 10, repeat('a', 64),
                 now())",
            "INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id,
                 document_id, status, extractor, parser_version, received_on, created_at)
             VALUES ($5, $1, $2, $3, $4, 'pending', 'pdf_text', 'rp1', '2026-07-01', now())",
            "INSERT INTO talent_profiles (id, organization_id, business_unit_id, candidate_id,
                 resume_parse_id, ai_scoring_grant_id, talent_pool_grant_id, text_config,
                 search_document, skill_keys, experience_months, index_version,
                 built_from_digest, refreshed_at)
             VALUES ($6, $1, $2, $3, $5, $7, $8, 'english', to_tsvector('english', 'rust'),
                 ARRAY['rust'], 24, 1, sha256('inputs'), now())",
            "INSERT INTO talent_profile_embeddings (organization_id, business_unit_id,
                 candidate_id, talent_profile_id, text_digest, model, dimensions, config_digest,
                 embedding, ai_scoring_grant_id, talent_pool_grant_id)
             VALUES ($1, $2, $3, $6, sha256('text'), $10, 768, $9,
                 array_fill(1, ARRAY[768])::vector, $7, $8)",
        ] {
            // Each statement uses a subset of the parameters; the casts type them all.
            let sql = format!(
                "WITH p AS (SELECT $1::uuid, $2::uuid, $3::uuid, $4::uuid, $5::uuid, $6::uuid,
                     $7::uuid, $8::uuid, $9::text, $10::text) {sql}"
            );
            sqlx::query(&sql)
                .bind(self.org.as_uuid())
                .bind(member.unit.as_uuid())
                .bind(member.candidate.as_uuid())
                .bind(document)
                .bind(parse)
                .bind(profile)
                .bind(scoring)
                .bind(pool_grant)
                .bind(&digest)
                .bind(model)
                .execute(&mut *tx)
                .await
                .expect("seed a profile");
        }
        tx.commit().await.expect("commit");
    }

    async fn maintain_with(
        &self,
        current: Option<Option<&EmbeddingConfiguration>>,
        policy: IndexPolicy,
    ) {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        hnsw::maintain(
            &mut tx,
            current,
            policy,
            start() + SignedDuration::from_mins(1),
        )
        .await
        .expect("maintain");
        tx.commit().await.expect("commit");
    }

    async fn maintain(&self) {
        let current = configuration("model-a");
        self.maintain_with(Some(Some(&current)), POLICY).await;
    }

    /// Every registry row of the organization: its ID, unit and state.
    async fn rows(&self) -> Vec<(Uuid, Uuid, String)> {
        let mut tx = self.raw().await;
        sqlx::query_as(
            "SELECT id, business_unit_id, state FROM talent_hnsw_indexes
             WHERE organization_id = $1 ORDER BY created_at, id",
        )
        .bind(self.org.as_uuid())
        .fetch_all(&mut *tx)
        .await
        .expect("the registry")
    }

    async fn states(&self) -> Vec<String> {
        self.rows().await.into_iter().map(|row| row.2).collect()
    }

    /// `None` when the row's index does not exist, otherwise whether it is valid.
    async fn index_is_valid(&self, id: Uuid) -> Option<bool> {
        sqlx::query_scalar("SELECT indisvalid FROM pg_index WHERE indexrelid = to_regclass($1)")
            .bind(index_name(TalentHnswIndexId::from_uuid(id)))
            .fetch_optional(&self.pool)
            .await
            .expect("pg_index")
    }

    fn executor(&self) -> IndexExecutor {
        IndexExecutor::new(
            Secret::new(self.role.options(&self.database)),
            Arc::new(ManualClock::new(start())),
        )
    }

    async fn execute(&self) {
        self.executor().run_once().await.expect("an executor pass");
    }

    /// One registered scope of five members, in `building`.
    async fn registered(&self) -> (Uuid, Vec<Member>) {
        let members = self.members(self.unit, "model-a", 5).await;
        self.maintain().await;
        let rows = self.rows().await;
        assert_eq!(rows.len(), 1);
        (rows[0].0, members)
    }

    /// A writer whose transaction stays open: a concurrent build waits for it after it created
    /// its still invalid index.
    async fn writer(&self) -> Transaction<'static, Postgres> {
        let mut tx = self.raw().await;
        sqlx::query("UPDATE talent_profile_embeddings SET model = model")
            .execute(&mut *tx)
            .await
            .expect("write");
        tx
    }

    /// Waits until the build of `id` created its index. Every turn is a round trip.
    async fn build_started(&self, id: Uuid) {
        while self.index_is_valid(id).await.is_none() {}
    }
}

#[tokio::test]
async fn a_scope_gets_an_index_above_the_limit_and_loses_it_under_half() {
    let w = world().await;
    let mut members = w.members(w.unit, "model-a", 4).await;
    w.maintain().await;
    assert_eq!(w.states().await, Vec::<String>::new(), "at the limit");

    members.extend(w.members(w.unit, "model-a", 1).await);
    w.maintain().await;
    assert_eq!(w.states().await, ["building"]);
    let id = w.rows().await[0].0;
    assert_eq!(w.index_is_valid(id).await, None, "serving runs no DDL");

    w.execute().await;
    assert_eq!(w.states().await, ["ready"]);
    assert_eq!(w.index_is_valid(id).await, Some(true));

    // A withdrawn candidate is not counted, although the vector is still stored.
    for member in &members[..3] {
        w.withdraw(member).await;
    }
    w.maintain().await;
    assert_eq!(w.states().await, ["ready"], "half the limit keeps it");

    w.withdraw(&members[3]).await;
    w.maintain().await;
    assert_eq!(w.states().await, ["dropping"]);
    w.execute().await;
    assert_eq!(w.states().await, Vec::<String>::new());
    assert_eq!(w.index_is_valid(id).await, None);
    w.close().await;
}

#[tokio::test]
async fn a_stale_configuration_or_a_missing_unit_retires_the_index() {
    let w = world().await;
    let (id, _) = w.registered().await;

    // A process that cannot know the configuration drops nothing.
    w.maintain_with(None, POLICY).await;
    assert_eq!(w.states().await, ["building"]);

    let other = configuration("model-b");
    w.maintain_with(Some(Some(&other)), POLICY).await;
    assert_eq!(w.states().await, ["dropping"]);
    w.execute().await;
    assert_eq!(w.rows().await, []);
    assert_eq!(w.index_is_valid(id).await, None);

    let mut tx = w.raw().await;
    sqlx::query(
        "INSERT INTO talent_hnsw_indexes (id, organization_id, business_unit_id, config_digest,
             dimensions, state, created_at, state_changed_at)
         VALUES (gen_random_uuid(), $1, gen_random_uuid(), $2, 768, 'ready', now(), now())",
    )
    .bind(w.org.as_uuid())
    .bind(configuration("model-b").digest(768))
    .execute(&mut *tx)
    .await
    .expect("the row of a deleted unit");
    tx.commit().await.expect("commit");
    w.maintain_with(None, POLICY).await;
    assert_eq!(w.states().await, ["dropping"]);
    w.close().await;
}

#[tokio::test]
async fn the_cap_counts_every_row_of_one_organization_dropping_ones_included() {
    let w = world().await;
    let policy = IndexPolicy {
        max_per_org: 1,
        ..POLICY
    };
    let second = testing::create_business_unit(&w.pool, w.org, "second").await;
    let members = w.members(w.unit, "model-a", 6).await;
    w.members(second, "model-a", 5).await;

    // Another organization's row takes no slot.
    let (other, other_unit) = testing::create_organization(&w.pool, "globex").await;
    let mut tx = w.raw().await;
    sqlx::query(
        "INSERT INTO talent_hnsw_indexes (id, organization_id, business_unit_id, config_digest,
             dimensions, state, created_at, state_changed_at)
         VALUES (gen_random_uuid(), $1, $2, $3, 768, 'building', now(), now())",
    )
    .bind(other.as_uuid())
    .bind(other_unit.as_uuid())
    .bind(configuration("model-a").digest(768))
    .execute(&mut *tx)
    .await
    .expect("another organization's row");
    tx.commit().await.expect("commit");

    let current = configuration("model-a");
    w.maintain_with(Some(Some(&current)), policy).await;
    w.maintain_with(Some(Some(&current)), policy).await;
    let rows = w.rows().await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1, w.unit.as_uuid(), "the larger scope first");

    for member in &members[..5] {
        w.withdraw(member).await;
    }
    w.maintain_with(Some(Some(&current)), policy).await;
    w.maintain_with(Some(Some(&current)), policy).await;
    assert_eq!(w.states().await, ["dropping"], "the index is still on disk");

    w.execute().await;
    w.maintain_with(Some(Some(&current)), policy).await;
    let rows = w.rows().await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1, second.as_uuid());
    w.close().await;
}

#[tokio::test]
async fn a_row_another_session_works_on_is_skipped() {
    let w = world().await;
    let (id, _) = w.registered().await;
    let mut holder = w.pool.acquire().await.expect("a connection");
    sqlx::query("SELECT pg_advisory_lock(hashtextextended('talent_hnsw:' || $1::text, 0))")
        .bind(id)
        .execute(&mut *holder)
        .await
        .expect("lock");

    w.execute().await;
    assert_eq!(w.states().await, ["building"]);
    assert_eq!(w.index_is_valid(id).await, None);
    holder.close().await.expect("close");
    w.close().await;
}

#[tokio::test]
async fn a_valid_index_whose_readiness_was_lost_is_marked_ready() {
    let w = world().await;
    let (_, _) = w.registered().await;
    w.execute().await;
    let mut tx = w.raw().await;
    sqlx::query("UPDATE talent_hnsw_indexes SET state = 'building'")
        .execute(&mut *tx)
        .await
        .expect("lose the update");
    tx.commit().await.expect("commit");

    w.execute().await;
    assert_eq!(w.states().await, ["ready"]);
    w.close().await;
}

#[tokio::test]
async fn a_cancelled_build_is_taken_over_and_ends_with_one_valid_index() {
    let w = world().await;
    let (id, _) = w.registered().await;
    let writer = w.writer().await;
    let executor = w.executor();
    let build = tokio::spawn(async move { executor.run_once().await });
    w.build_started(id).await;
    build.abort();
    assert!(build.await.expect_err("cancelled").is_cancelled());
    // The server notices a gone client only when its statement ends: end it now.
    let ended: bool = sqlx::query_scalar(
        "SELECT pg_terminate_backend(pid, 10000) FROM pg_stat_activity
         WHERE datname = current_database() AND query LIKE 'CREATE INDEX CONCURRENTLY%'",
    )
    .fetch_one(&w.pool)
    .await
    .expect("terminate");
    assert!(ended);
    assert_eq!(w.index_is_valid(id).await, Some(false));
    drop(writer);

    w.execute().await;
    assert_eq!(w.states().await, ["ready"]);
    assert_eq!(w.index_is_valid(id).await, Some(true));
    let indexes: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_indexes WHERE indexname LIKE 'talent_hnsw_%'
           AND indexdef LIKE '%USING hnsw%'",
    )
    .fetch_one(&w.pool)
    .await
    .expect("count");
    assert_eq!(indexes, 1);
    w.close().await;
}

#[tokio::test]
async fn a_build_whose_row_was_retired_meanwhile_drops_its_index() {
    let w = world().await;
    let (id, _) = w.registered().await;
    let writer = w.writer().await;
    let executor = w.executor();
    let build = tokio::spawn(async move { executor.run_once().await });
    w.build_started(id).await;
    let other = configuration("model-b");
    w.maintain_with(Some(Some(&other)), POLICY).await;
    writer.commit().await.expect("commit");

    build.await.expect("join").expect("a pass");
    assert_eq!(w.states().await, ["dropping"]);
    assert_eq!(w.index_is_valid(id).await, None);
    w.close().await;
}

#[tokio::test]
async fn one_index_of_the_table_is_built_at_a_time() {
    let w = world().await;
    let (first, _) = w.registered().await;
    let writer = w.writer().await;
    let executor = w.executor();
    let build = tokio::spawn(async move { executor.run_once().await });
    w.build_started(first).await;
    let second = testing::create_business_unit(&w.pool, w.org, "second").await;
    w.members(second, "model-a", 5).await;
    w.maintain().await;
    let rows = w.rows().await;
    let other = rows
        .iter()
        .find(|row| row.0 != first)
        .expect("a second row")
        .0;

    w.execute().await;
    assert_eq!(w.states().await, ["building", "building"]);
    assert_eq!(w.index_is_valid(other).await, None);

    writer.commit().await.expect("commit");
    build.await.expect("join").expect("a pass");
    w.execute().await;
    assert_eq!(w.states().await, ["ready", "ready"]);
    assert_eq!(w.index_is_valid(other).await, Some(true));
    w.close().await;
}
