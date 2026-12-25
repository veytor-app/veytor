//! The resume parse workers take a fixed number of the workers' connections: Underway holds one
//! for the whole task, and the job needs a second one (resume matching spec §6.1).

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::image::{ImageFailure, ImageFormat, ImageSanitizer};
use ats_core::ai::{BoxFuture, FakeProvider, ManualClock};
use ats_core::auth::OrgRole;
use ats_core::country_packs::Purpose;
use ats_core::db;
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId};
use ats_core::privacy::consents::ConsentAction;
use ats_core::queue::{ParseResumeInput, RecoverResumesInput, ResumeQueue};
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

/// The parses of this test are of text documents, so no image reaches it.
struct NoImages;

impl ImageSanitizer for NoImages {
    fn sanitize<'a>(
        &'a self,
        _format: ImageFormat,
        image: &'a [u8],
    ) -> BoxFuture<'a, Result<Vec<u8>, ImageFailure>> {
        Box::pin(async move { Ok(image.to_vec()) })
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
        images: Arc::new(NoImages),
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
    // A parse that waits or runs has a job that is not finished.
    let inputs: Vec<ParseResumeInput> = parse_inputs(&pool, org, unit, candidate).await;
    assert_eq!(inputs.len(), PARSE_CONCURRENCY + 1);
    for input in &inputs {
        assert!(live(&pool, resumes.queues(), input).await);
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
    let queues = resumes.queues().clone();
    workers.shutdown().await.expect("workers stop");
    for input in &inputs {
        assert!(!live(&pool, &queues, input).await);
    }
    pool.close().await;
}

async fn parse_inputs(
    pool: &sqlx::PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Vec<ParseResumeInput> {
    let mut tx = pool.begin().await.expect("begin");
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .expect("system access");
    let ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM resume_parses WHERE organization_id = $1")
            .bind(org.as_uuid())
            .fetch_all(&mut *tx)
            .await
            .expect("the parses");
    ids.into_iter()
        .map(|parse_id| ParseResumeInput {
            organization_id: org.as_uuid(),
            business_unit_id: unit.as_uuid(),
            candidate_id: candidate.as_uuid(),
            parse_id,
        })
        .collect()
}

async fn live(pool: &sqlx::PgPool, queue: &dyn ResumeQueue, input: &ParseResumeInput) -> bool {
    let mut connection = pool.acquire().await.expect("a connection");
    queue
        .parse_is_live(&mut connection, input)
        .await
        .expect("read the queue")
}

/// One run of `resumes.recover` goes through the queue organization by organization.
#[tokio::test]
async fn a_recovery_run_continues_on_the_queue_until_every_organization_is_done() {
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
    testing::create_organization(&pool, "acme").await;
    testing::create_organization(&pool, "globex").await;

    let clock = Arc::new(ManualClock::new(jiff::Timestamp::now()));
    let (entered, _entries) = mpsc::unbounded_channel();
    let mut settings = WorkerSettings::new(testing::digest_keys());
    settings.resumes = Some(ResumeSettings {
        gateway: fake_gateway(Arc::new(FakeProvider::new()), clock)
            .with_authorization_pool(pool.clone()),
        extractor: Arc::new(Held {
            entered,
            release: Arc::new(Semaphore::new(0)),
        }),
        images: Arc::new(NoImages),
        lock_timeout: Duration::from_secs(5),
    });
    let workers = Workers::start_with(pool.clone(), settings)
        .await
        .expect("start workers");
    workers
        .resumes()
        .expect("the resume workers")
        .recover()
        .enqueue(&RecoverResumesInput::default())
        .await
        .expect("enqueue");

    for _ in 0..2 {
        let finished = tokio::time::timeout(WAIT, async {
            loop {
                let note = done.recv().await.expect("notification");
                if note.payload().starts_with("resumes.recover:") {
                    break note.payload().to_owned();
                }
            }
        })
        .await
        .expect("a recovery task");
        assert_eq!(finished, "resumes.recover:succeeded");
    }
    workers.shutdown().await.expect("shut down");
}
