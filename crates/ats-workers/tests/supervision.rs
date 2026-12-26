//! A worker or scheduler that ends on its own starts again, on a real PostgreSQL 17 queue.

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::FakeProvider;
use ats_core::ai::ManualClock;
use ats_core::auth::OrgRole;
use ats_core::db;
use ats_core::email::{
    BoxFuture, EmailError, EmailSender, OutboundEmail, RecordingEmailSender, SentEmail,
};
use ats_core::fast_apply::delivery::ConfirmationMail;
use ats_core::offers::links::OfferLinkKey;
use ats_core::privacy::audit::Actor;
use ats_core::privacy::jobs::{DELIVER_NOTICE_JOB, DeliverNotice, RETENTION_SWEEP_JOB};
use ats_core::privacy::notice::{self, AuditContext, Dispatcher};
use ats_core::secret::Secret;
use ats_core::storage::LocalFsObjectStore;
use ats_core::testing::ai_feature::fake_gateway;
use ats_core::testing::{self, TestDatabase};
use ats_core::webhooks::settings::WebhookSettings;
use ats_workers::resume_jobs::{ResumeSettings, SandboxExtractor};
use ats_workers::stage_entry::StageEntrySettings;
use ats_workers::webhook_transport::HttpWebhookTransport;
use ats_workers::webhooks::WebhookWorkerSettings;
use ats_workers::{WorkerSettings, Workers};
use common::proxy::Proxy;
use common::{DONE_CHANNEL, DONE_TRIGGER};
use jiff::Timestamp;
use sqlx::PgPool;
use sqlx::postgres::PgListener;
use tokio::sync::{Semaphore, mpsc};

/// Bounds every wait on a signal; a wait normally ends in milliseconds or a few seconds.
const WAIT: Duration = Duration::from_secs(60);
/// Jobs with and without a schedule start at least this many workers and schedulers.
const CONNECTIONS_REFUSED: usize = 20;
const EVERY_SECOND: &str = "* * * * * *[UTC]";

/// A migrated database with a completion trigger, and one candidate whose privacy notice is due.
struct Fixture {
    db: TestDatabase,
    pool: PgPool,
    clock: Arc<ManualClock>,
    notice: DeliverNotice,
}

impl Fixture {
    async fn create() -> Self {
        let db = TestDatabase::create().await;
        let pool = db::connect(&db.settings()).await.expect("connect");
        db::migrate(&pool).await.expect("migrate");
        sqlx::raw_sql(DONE_TRIGGER)
            .execute(&pool)
            .await
            .expect("install the completion trigger");
        let now: Timestamp = "2026-12-01T10:00:00Z".parse().expect("time");
        let (org, unit) = testing::create_organization(&pool, "supervision").await;
        let owner =
            testing::insert_user(&pool, org, "owner@example.test", OrgRole::Owner, None).await;
        let email = "candidate@example.test";
        let candidate =
            testing::insert_candidate(&pool, org, unit, owner, "Due Notice", email, now).await;
        let audit = AuditContext {
            actor: Actor::User(owner),
            trace_id: None,
        };
        let mut tx = testing::tenant_tx(&pool, org).await;
        let attempt = notice::on_created(
            &mut tx,
            &testing::digest_keys(),
            unit,
            candidate,
            Some(email),
            false,
            Some("https://ats.veytor.test"),
            &audit,
            now,
        )
        .await
        .expect("record the notice")
        .expect("a notice attempt");
        tx.commit().await.expect("commit");
        let notice = DeliverNotice {
            organization_id: org.as_uuid(),
            business_unit_id: unit.as_uuid(),
            candidate_id: candidate.as_uuid(),
            attempt_id: attempt,
        };
        Self {
            db,
            pool,
            clock: Arc::new(ManualClock::new(now)),
            notice,
        }
    }

    fn settings(&self, sender: Arc<dyn EmailSender>) -> WorkerSettings {
        let mut settings = WorkerSettings::new(testing::digest_keys());
        settings.clock = self.clock.clone();
        settings.notice_dispatcher = Some(Dispatcher {
            pool: self.pool.clone(),
            keys: testing::digest_keys(),
            sender,
            clock: self.clock.clone(),
            public_origin: "https://ats.veytor.test".to_owned(),
            trusted_origins: Vec::new(),
            recovery_origin: None,
        });
        settings
    }

    async fn listen(&self, channel: &str) -> PgListener {
        let mut listener = PgListener::connect_with(&self.pool)
            .await
            .expect("listener");
        listener.listen(channel).await.expect("listen");
        listener
    }
}

#[tokio::test]
async fn workers_that_could_not_connect_deliver_a_queued_notice_without_a_restart() {
    let fixture = Fixture::create().await;
    let mut done = fixture.listen(DONE_CHANNEL).await;
    let mut proxy = Proxy::start(fixture.db.connect_options());
    let sender = Arc::new(RecordingEmailSender::new());
    let workers = Workers::start_with(proxy.pool(&fixture.db), fixture.settings(sender.clone()))
        .await
        .expect("start workers");
    proxy.cut();
    proxy.restore_after_refusing(CONNECTIONS_REFUSED).await;

    workers
        .deliver_notice()
        .expect("the notice job")
        .enqueue(&fixture.notice)
        .await
        .expect("enqueue");
    let state = common::done_of(&mut done, DELIVER_NOTICE_JOB).await;
    assert_eq!(state, format!("{DELIVER_NOTICE_JOB}:succeeded"));
    assert_eq!(sender.sent().len(), 1);
    workers.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn a_scheduler_that_could_not_connect_enqueues_again() {
    let fixture = Fixture::create().await;
    let mut done = fixture.listen(DONE_CHANNEL).await;
    let mut proxy = Proxy::start(fixture.db.connect_options());
    let mut settings = WorkerSettings::new(testing::digest_keys());
    settings.retention_sweep = EVERY_SECOND.parse().expect("schedule");
    let workers = Workers::start_with(proxy.pool(&fixture.db), settings)
        .await
        .expect("start workers");
    proxy.cut();
    proxy.restore_after_refusing(CONNECTIONS_REFUSED - 2).await;

    let state = common::done_of(&mut done, RETENTION_SWEEP_JOB).await;
    assert_eq!(state, format!("{RETENTION_SWEEP_JOB}:succeeded"));
    workers.shutdown().await.expect("shutdown");
}

/// Enough refusals to move a scheduler that drops one tick for each of them further ahead than
/// [`WAIT`], even when all the schedulers share them.
const REFUSALS_DURING_AN_OUTAGE: usize = 2_000;

#[tokio::test]
async fn a_scheduler_that_ran_through_an_outage_enqueues_again() {
    let fixture = Fixture::create().await;
    notify_added_tasks(&fixture.pool).await;
    let mut added = fixture.listen("test_task_added").await;
    let mut proxy = Proxy::start(fixture.db.connect_options());
    let mut settings = WorkerSettings::new(testing::digest_keys());
    settings.retention_sweep = EVERY_SECOND.parse().expect("schedule");
    settings.restart.renew = Duration::from_secs(3);
    settings.restart.max = Duration::from_secs(1);
    let workers = Workers::start_with(proxy.pool(&fixture.db), settings)
        .await
        .expect("start workers");
    // The scheduler is running once it has enqueued.
    common::done_of(&mut added, RETENTION_SWEEP_JOB).await;

    proxy.cut();
    proxy
        .restore_after_refusing(REFUSALS_DURING_AN_OUTAGE)
        .await;

    let mut added = fixture.listen("test_task_added").await;
    common::done_of(&mut added, RETENTION_SWEEP_JOB).await;
    // A scheduler not yet renewed holds its lock on a connection the outage cut, and releasing
    // it reports that. Only the enqueue is under test here.
    let _ = workers.shutdown().await;
}

#[tokio::test]
async fn a_scheduler_whose_lock_release_never_answers_is_replaced() {
    let fixture = Fixture::create().await;
    notify_added_tasks(&fixture.pool).await;
    let mut added = fixture.listen("test_task_added").await;
    let proxy = Proxy::start(fixture.db.connect_options());
    let mut settings = WorkerSettings::new(testing::digest_keys());
    settings.retention_sweep = EVERY_SECOND.parse().expect("schedule");
    settings.restart.renew = Duration::from_secs(3);
    settings.restart.halt = Duration::from_secs(1);
    settings.restart.standby = Duration::from_millis(100);
    let workers = Workers::start_with(proxy.pool(&fixture.db), settings)
        .await
        .expect("start workers");
    common::done_of(&mut added, RETENTION_SWEEP_JOB).await;
    let schedulers = workers
        .jobs()
        .iter()
        .filter(|(_, scheduled)| *scheduled)
        .count();

    let mut stalled = proxy.stall_releases();
    // Every scheduler holds its lock on a connection that will never answer its release.
    for _ in 0..schedulers {
        tokio::time::timeout(WAIT, stalled.recv())
            .await
            .expect("every scheduler is renewed")
            .expect("proxy thread");
    }
    proxy.answer_releases();

    // Only a replacement can enqueue now, once the old connection is closed and its lock free.
    let mut added = fixture.listen("test_task_added").await;
    common::done_of(&mut added, RETENTION_SWEEP_JOB).await;
    workers.shutdown().await.expect("shutdown");
}

/// Notifies `test_task_added` for every task enqueued from now on.
async fn notify_added_tasks(pool: &PgPool) {
    sqlx::raw_sql(
        "CREATE FUNCTION public.test_task_added() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN PERFORM pg_notify('test_task_added', NEW.task_queue_name || ':added'); RETURN NEW; END $$;
         CREATE TRIGGER test_task_added AFTER INSERT ON underway.task
           FOR EACH ROW EXECUTE FUNCTION public.test_task_added();",
    )
    .execute(pool)
    .await
    .expect("install the enqueue trigger");
}

/// Returns once `count` worker and scheduler runs have ended on their own.
async fn ended_runs(workers: &Workers, count: u64) {
    let mut runs = workers.ended_runs();
    tokio::time::timeout(WAIT, runs.wait_for(|runs| *runs >= count))
        .await
        .expect("the runs end")
        .expect("the workers are running");
}

#[tokio::test]
async fn every_started_job_is_supervised_with_its_scheduler() {
    let fixture = Fixture::create().await;
    let sender: Arc<dyn EmailSender> = Arc::new(RecordingEmailSender::new());
    let mut settings = fixture.settings(sender.clone());
    settings.storage = Some(Arc::new(LocalFsObjectStore::new(
        std::env::temp_dir(),
        Secret::new(vec![7; 32]),
        1024,
        fixture.clock.clone(),
    )));
    settings.stage_entry = Some(StageEntrySettings {
        sender: Some(sender.clone()),
        clock: fixture.clock.clone(),
        public_origin: None,
        lock_timeout: WAIT,
        send_deadline: WAIT,
    });
    settings.offer_mail = Some(ats_core::offers::delivery::Settings {
        sender: sender.clone(),
        public_origin: "https://ats.veytor.test".to_owned(),
        link_key: OfferLinkKey::new([0x42; 32]),
        digest_keys: testing::digest_keys(),
        lock_timeout: WAIT,
        monotonic: Arc::new(std::time::Instant::now),
        clock: fixture.clock.clone(),
    });
    settings.resumes = Some(ResumeSettings {
        gateway: fake_gateway(Arc::new(FakeProvider::new()), fixture.clock.clone())
            .with_authorization_pool(fixture.pool.clone()),
        extractor: Arc::new(SandboxExtractor::of_server("unused")),
        images: Arc::new(SandboxExtractor::of_server("unused")),
        lock_timeout: WAIT,
    });
    settings.confirmation_mail = Some(ConfirmationMail::new(
        fixture.pool.clone(),
        testing::digest_keys(),
        sender,
        "https://ats.veytor.test".to_owned(),
        fixture.clock.clone(),
        WAIT,
        WAIT,
    ));
    let webhooks = WebhookSettings::from_lookup(|_| None).expect("default webhook settings");
    settings.webhooks = Some(WebhookWorkerSettings {
        keys: None,
        transport: Arc::new(
            HttpWebhookTransport::new(webhooks.addresses.clone()).expect("transport"),
        ),
        settings: Arc::new(webhooks),
        lock_timeout: WAIT,
    });
    let workers = Workers::start_with(fixture.pool.clone(), settings)
        .await
        .expect("start workers");
    common::assert_every_queue_is_supervised(&fixture.pool, &workers).await;
    workers.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn another_process_schedules_a_job_after_the_lock_holder_stops() {
    let fixture = Fixture::create().await;
    notify_added_tasks(&fixture.pool).await;
    let settings = || {
        let mut settings = WorkerSettings::new(testing::digest_keys());
        settings.retention_sweep = EVERY_SECOND.parse().expect("schedule");
        settings.restart.standby = Duration::from_millis(100);
        settings
    };

    let mut added = fixture.listen("test_task_added").await;
    let first = Workers::start_with(fixture.pool.clone(), settings())
        .await
        .expect("start the first workers");
    // The first scheduler holds the lock once it has enqueued.
    common::done_of(&mut added, RETENTION_SWEEP_JOB).await;

    let second = Workers::start_with(fixture.pool.clone(), settings())
        .await
        .expect("start the second workers");
    let schedulers = second
        .jobs()
        .iter()
        .filter(|(_, scheduled)| *scheduled)
        .count();
    // Its schedulers find the locks held. The count is of runs, so one of them may not have
    // tried yet; that one takes the lock as soon as it is free.
    ended_runs(&second, schedulers as u64).await;
    first.shutdown().await.expect("stop the first workers");

    // Only the second process can enqueue now.
    let mut added = fixture.listen("test_task_added").await;
    common::done_of(&mut added, RETENTION_SWEEP_JOB).await;
    second.shutdown().await.expect("stop the second workers");
}

/// Accepts an email only once the test releases it.
struct HeldSender {
    inner: RecordingEmailSender,
    entered: mpsc::UnboundedSender<()>,
    release: Semaphore,
}

impl EmailSender for HeldSender {
    fn send(&self, email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
        Box::pin(async move {
            let _ = self.entered.send(());
            let _permit = self.release.acquire().await.expect("open semaphore");
            self.inner.send(email).await
        })
    }
}

#[tokio::test]
async fn shutdown_during_a_backoff_returns_and_a_running_task_still_finishes() {
    let fixture = Fixture::create().await;
    // Every scheduled enqueue fails, which ends the scheduler.
    sqlx::raw_sql(
        "CREATE FUNCTION public.test_refuse_sweep() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION 'refused by the test'; END $$;
         CREATE TRIGGER test_refuse_sweep BEFORE INSERT ON underway.task
           FOR EACH ROW WHEN (NEW.task_queue_name = 'privacy.retention_sweep')
           EXECUTE FUNCTION public.test_refuse_sweep();",
    )
    .execute(&fixture.pool)
    .await
    .expect("install the refusing trigger");
    let (entered, mut sending) = mpsc::unbounded_channel();
    let sender = Arc::new(HeldSender {
        inner: RecordingEmailSender::new(),
        entered,
        release: Semaphore::new(0),
    });
    let mut settings = fixture.settings(sender.clone());
    settings.retention_sweep = EVERY_SECOND.parse().expect("schedule");
    settings.restart.initial = WAIT * 60;
    settings.restart.max = WAIT * 60;
    let workers = Workers::start_with(fixture.pool.clone(), settings)
        .await
        .expect("start workers");

    workers
        .deliver_notice()
        .expect("the notice job")
        .enqueue(&fixture.notice)
        .await
        .expect("enqueue");
    tokio::time::timeout(WAIT, sending.recv())
        .await
        .expect("the notice is being sent");
    ended_runs(&workers, 1).await;

    let mut shutdown = std::pin::pin!(workers.shutdown());
    assert!(
        tokio::time::timeout(Duration::from_millis(500), &mut shutdown)
            .await
            .is_err(),
        "shutdown waits for the running task"
    );
    sender.release.add_permits(1);
    tokio::time::timeout(Duration::from_secs(10), shutdown)
        .await
        .expect("shutdown does not wait out the backoff")
        .expect("shutdown");
    assert_eq!(sender.inner.sent().len(), 1);
}
