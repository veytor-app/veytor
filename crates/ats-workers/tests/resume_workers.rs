//! The resume parse workers take a fixed number of the workers' connections: Underway holds one
//! for the whole task, and the job needs a second one (resume matching spec §6.1).

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::{BoxFuture, FakeProvider, ManualClock};
use ats_core::auth::OrgRole;
use ats_core::country_packs::Purpose;
use ats_core::db;
use ats_core::privacy::consents::ConsentAction;
use ats_core::queue::PURGE_AI_DERIVED_QUEUE;
use ats_core::resumes::hooks::Hooks;
use ats_core::resumes::job::{Extracted, ExtractionFailure, TextExtractor};
use ats_core::resumes::{Extractor, ParseFailureCode};
use ats_core::secret::Secret;
use ats_core::storage::{ContentKind, LocalFsObjectStore, ObjectKey, ObjectStore};
use ats_core::testing::ai_feature::{append_consent, fake_gateway};
use ats_core::testing::{self, TestDatabase};
use ats_workers::resume_jobs::{PARSE_CONCURRENCY, ResumeSettings};
use ats_workers::{NOOP_JOB, Noop, WorkerSettings, Workers};
use sqlx::postgres::PgListener;
use tokio::sync::{Semaphore, mpsc};
use uuid::Uuid;

/// The longest a test waits for a parse to reach the extraction: a bound, not a delay.
const WAIT: Duration = Duration::from_secs(60);

/// Holds every parse inside its task until the test releases them.
struct Held {
    entered: mpsc::UnboundedSender<()>,
    release: Arc<Semaphore>,
}

impl TextExtractor for Held {
    fn extract<'a>(
        &'a self,
        _extractor: Extractor,
        _document: &'a [u8],
    ) -> BoxFuture<'a, Result<Extracted, ExtractionFailure>> {
        Box::pin(async move {
            self.entered.send(()).expect("the test listens");
            let _released = self.release.acquire().await.expect("open");
            Err(ExtractionFailure::Document(ParseFailureCode::Unreadable))
        })
    }
}

#[tokio::test]
async fn parses_beyond_the_cap_wait_and_other_jobs_still_run() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    sqlx::raw_sql(
        "CREATE FUNCTION public.test_task_done() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           PERFORM pg_notify('test_task_done', NEW.task_queue_name || ':' || NEW.state::text);
           RETURN NEW;
         END $$;
         CREATE TRIGGER test_task_done AFTER UPDATE OF state ON underway.task
           FOR EACH ROW WHEN (NEW.state IN ('succeeded', 'failed', 'cancelled'))
           EXECUTE FUNCTION public.test_task_done();",
    )
    .execute(&pool)
    .await
    .expect("the completion trigger");
    let mut done = PgListener::connect_with(&pool).await.expect("listener");
    done.listen("test_task_done").await.expect("listen");

    let now = jiff::Timestamp::now();
    let clock = Arc::new(ManualClock::new(now));
    let files = tempfile::tempdir().expect("a directory");
    let store = Arc::new(LocalFsObjectStore::new(
        files.path().to_owned(),
        Secret::new(vec![7; 32]),
        1 << 20,
        clock.clone(),
    ));
    let (entered, mut entries) = mpsc::unbounded_channel();
    let release = Arc::new(Semaphore::new(0));
    let mut settings = WorkerSettings::new(testing::digest_keys());
    settings.storage = Some(store.clone());
    settings.resumes = Some(ResumeSettings {
        gateway: fake_gateway(Arc::new(FakeProvider::new()), clock)
            .with_authorization_pool(pool.clone()),
        extractor: Arc::new(Held {
            entered,
            release: release.clone(),
        }),
        lock_timeout: Duration::from_secs(5),
    });
    let workers = Workers::start_with(pool.clone(), settings)
        .await
        .expect("start workers");

    let (org, unit) = testing::create_organization(&pool, "acme").await;
    let owner = testing::insert_user(&pool, org, "owner@acme.test", OrgRole::Owner, None).await;
    let candidate =
        testing::insert_candidate(&pool, org, unit, owner, "Ana", "ana@acme.test", now).await;
    append_consent(
        &pool,
        org,
        unit,
        candidate,
        Purpose::AiScoring,
        ConsentAction::Granted,
        1,
        None,
        now,
    )
    .await;
    let keys = testing::digest_keys();
    let resumes = workers.resumes().expect("the resume workers");
    let hooks = Hooks {
        keys: &keys,
        queue: resumes.queues(),
    };
    for _ in 0..=PARSE_CONCURRENCY {
        let id = Uuid::new_v4();
        let key =
            ObjectKey::for_organization(org.as_uuid(), "resumes", &id.to_string()).expect("a key");
        store
            .put(&key, b"%PDF-1.4", ContentKind::Pdf)
            .await
            .expect("store");
        let mut insert = pool.begin().await.expect("begin");
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *insert)
            .await
            .expect("system access");
        sqlx::query(
            "INSERT INTO candidate_documents (id, organization_id, business_unit_id,
                 candidate_id, kind, object_key, content_kind, size_bytes, sha256, created_at,
                 channel, review_status)
             VALUES ($1, $2, $3, $4, 'resume', $5, 'pdf', 8,
                 encode(sha256(convert_to($1::text, 'UTF8')), 'hex'), now(), 'staff_upload',
                 'accepted')",
        )
        .bind(id)
        .bind(org.as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(key.to_string())
        .execute(&mut *insert)
        .await
        .expect("the document");
        insert.commit().await.expect("commit");
        let mut tx = testing::tenant_tx(&pool, org).await;
        hooks
            .document_eligible(&mut tx, unit, candidate, id, now)
            .await
            .expect("the hook");
        tx.commit().await.expect("commit");
    }

    for _ in 0..PARSE_CONCURRENCY {
        tokio::time::timeout(WAIT, entries.recv())
            .await
            .expect("a parse starts")
            .expect("open");
    }
    workers.noop().enqueue(&Noop {}).await.expect("enqueue");
    assert_eq!(
        common::done_of(&mut done, NOOP_JOB).await,
        format!("{NOOP_JOB}:succeeded")
    );
    assert!(entries.try_recv().is_err(), "a parse ran past the cap");

    release.add_permits(PARSE_CONCURRENCY + 1);
    tokio::time::timeout(WAIT, entries.recv())
        .await
        .expect("the waiting parse starts")
        .expect("open");
    workers.shutdown().await.expect("workers stop");
    pool.close().await;
}

/// Data of a withdrawn consent stays stored until a purge succeeds, so none is given up.
#[tokio::test]
async fn a_purge_that_fails_more_often_than_a_job_is_usually_tried_still_completes() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    // A sequence is not rolled back, so the first six updates are refused. The retries of the
    // queue are made due at once.
    sqlx::raw_sql(
        "CREATE SEQUENCE public.refused;
         CREATE FUNCTION public.refuse_six() RETURNS trigger LANGUAGE plpgsql
         SECURITY DEFINER AS $$
         BEGIN
           IF nextval('public.refused') <= 6 THEN RAISE EXCEPTION 'refused'; END IF;
           RETURN NEW;
         END $$;
         CREATE TRIGGER refuse_six BEFORE UPDATE ON resume_parses
           FOR EACH ROW EXECUTE FUNCTION public.refuse_six();
         CREATE FUNCTION public.test_no_delay() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           NEW.delay := interval '0';
           RETURN NEW;
         END $$;
         CREATE TRIGGER test_no_delay BEFORE INSERT OR UPDATE ON underway.task
           FOR EACH ROW EXECUTE FUNCTION public.test_no_delay();
         CREATE FUNCTION public.test_task_done() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           PERFORM pg_notify('test_task_done', NEW.task_queue_name || ':' || NEW.state::text);
           RETURN NEW;
         END $$;
         CREATE TRIGGER test_task_done AFTER UPDATE OF state ON underway.task
           FOR EACH ROW WHEN (NEW.state IN ('succeeded', 'failed', 'cancelled'))
           EXECUTE FUNCTION public.test_task_done();",
    )
    .execute(&pool)
    .await
    .expect("the triggers");
    let mut done = PgListener::connect_with(&pool).await.expect("listener");
    done.listen("test_task_done").await.expect("listen");

    let now = jiff::Timestamp::now();
    let (org, unit) = testing::create_organization(&pool, "acme").await;
    let owner = testing::insert_user(&pool, org, "owner@acme.test", OrgRole::Owner, None).await;
    let candidate =
        testing::insert_candidate(&pool, org, unit, owner, "Ana", "ana@acme.test", now).await;
    // A parse stored under a grant that is not the active one.
    let mut insert = pool.begin().await.expect("begin");
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *insert)
        .await
        .expect("system access");
    let document = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO candidate_documents (id, organization_id, business_unit_id, candidate_id,
             kind, object_key, content_kind, size_bytes, sha256, created_at, channel)
         VALUES ($1, $2, $3, $4, 'resume', 'key/' || $1, 'pdf', 8, repeat('a', 64), now(),
             'staff_upload')",
    )
    .bind(document)
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(candidate.as_uuid())
    .execute(&mut *insert)
    .await
    .expect("the document");
    sqlx::query(
        "INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id,
             document_id, status, extractor, parser_version, source_text, source_text_sha256,
             parsed_profile_json, consent_grant_id, received_on, created_at, completed_at)
         VALUES (gen_random_uuid(), $1, $2, $3, $4, 'succeeded', 'pdf_text', 'rp1', 'text',
             sha256('text'), '{}', gen_random_uuid(), current_date, now(), now())",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(candidate.as_uuid())
    .bind(document)
    .execute(&mut *insert)
    .await
    .expect("the parse");
    insert.commit().await.expect("commit");

    let mut settings = WorkerSettings::new(testing::digest_keys());
    settings.resumes = Some(ResumeSettings {
        gateway: fake_gateway(
            Arc::new(FakeProvider::new()),
            Arc::new(ManualClock::new(now)),
        )
        .with_authorization_pool(pool.clone()),
        extractor: Arc::new(Held {
            entered: mpsc::unbounded_channel().0,
            release: Arc::new(Semaphore::new(0)),
        }),
        lock_timeout: Duration::from_secs(5),
    });
    let workers = Workers::start_with(pool.clone(), settings)
        .await
        .expect("start workers");
    let mut tx = testing::tenant_tx(&pool, org).await;
    let keys = testing::digest_keys();
    let resumes = workers.resumes().expect("the resume workers");
    Hooks {
        keys: &keys,
        queue: resumes.queues(),
    }
    .consent_withdrawn(&mut tx, unit, candidate)
    .await
    .expect("the hook");
    tx.commit().await.expect("commit");

    assert_eq!(
        tokio::time::timeout(WAIT, common::done_of(&mut done, PURGE_AI_DERIVED_QUEUE))
            .await
            .expect("the purge ends"),
        format!("{PURGE_AI_DERIVED_QUEUE}:succeeded")
    );
    workers.shutdown().await.expect("workers stop");
    pool.close().await;
}
