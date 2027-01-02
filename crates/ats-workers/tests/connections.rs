//! The connections the workers hold while idle, and the one notification listener of each job's
//! worker, which carries both its channels.

#[path = "../../ats-core/tests/screening_support/mod.rs"]
mod screening_support;

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::{FakeProvider, ManualClock};
use ats_core::auth::sessions::StaffPrincipal;
use ats_core::email::RecordingEmailSender;
use ats_core::extensions::interviewer::{
    AiInterviewer, Error, RoomOperation, RoomResult, StaffOperation, StaffResult,
};
use ats_core::fast_apply::delivery::ConfirmationMail;
use ats_core::identity::channel::RecordingCodeChannel;
use ats_core::identity::notice::NoticeLane;
use ats_core::ids::BusinessUnitId;
use ats_core::interviews::room::{
    ATTEMPT_DEADLINE_JOB, EXPIRE_SWEEP_JOB as INTERVIEW_SWEEP_JOB, OPT_OUT_NOTICE_JOB,
};
use ats_core::interviews::room::{OptOutNotice, RoomLink};
use ats_core::messaging::ChannelKind;
use ats_core::offers::links::OfferLinkKey;
use ats_core::privacy::notice::Dispatcher;
use ats_core::secret::Secret;
use ats_core::storage::BoxFuture;
use ats_core::storage::LocalFsObjectStore;
use ats_core::testing;
use ats_core::testing::ai_feature::fake_gateway;
use ats_core::testing::fake_channel::FakeChannel;
use ats_core::webhooks::settings::WebhookSettings;
use ats_workers::resume_jobs::ResumeSettings;
use ats_workers::resume_jobs::SandboxExtractor;
use ats_workers::screening::ScreeningSettings;
use ats_workers::stage_entry::StageEntrySettings;
use ats_workers::talent_jobs::DEFAULT_INDEX_POLL_SECONDS;
use ats_workers::webhook_transport::HttpWebhookTransport;
use ats_workers::webhooks::WebhookWorkerSettings;
use ats_workers::{IDLE_CONNECTIONS, JOB_WORKERS, SCHEDULERS, WorkerSettings, Workers};
use screening_support::Fixture;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

const WAIT: Duration = Duration::from_secs(60);
const ORIGIN: &str = "https://jobs.example.test";
const WORKERS_APPLICATION: &str = "workers-under-test";

/// An interviewer that is available, so that the workers register its jobs.
#[derive(Debug)]
struct AvailableInterviewer;

impl AiInterviewer for AvailableInterviewer {
    fn available(&self) -> bool {
        true
    }

    fn staff<'a>(
        &'a self,
        _: &'a StaffPrincipal,
        _: BusinessUnitId,
        _: StaffOperation,
    ) -> BoxFuture<'a, Result<StaffResult, Error>> {
        Box::pin(async { Err(Error::Disabled) })
    }

    fn room<'a>(
        &'a self,
        _: RoomLink,
        _: RoomOperation,
    ) -> BoxFuture<'a, Result<RoomResult, Error>> {
        Box::pin(async { Err(Error::Disabled) })
    }

    fn deliver_opt_out<'a>(&'a self, _: OptOutNotice) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async { Err(Error::Disabled) })
    }
}

/// Settings with which every job starts.
fn every_job(fixture: &Fixture, files: &std::path::Path) -> WorkerSettings {
    let pool = fixture.pool.clone();
    let keys = fixture.digest_keys.clone();
    let clock = Arc::new(ManualClock::new(jiff::Timestamp::now()));
    let email = Arc::new(RecordingEmailSender::new());
    let lock_timeout = Duration::from_secs(5);
    let webhooks = WebhookSettings::default();
    let mut settings = WorkerSettings::new(keys.clone());
    settings.storage = Some(Arc::new(LocalFsObjectStore::new(
        files.to_owned(),
        Secret::new(vec![7; 32]),
        1 << 20,
        clock.clone(),
    )));
    settings.notice_dispatcher = Some(Dispatcher {
        pool: pool.clone(),
        keys: keys.clone(),
        sender: email.clone(),
        clock: clock.clone(),
        public_origin: ORIGIN.to_owned(),
        trusted_origins: Default::default(),
        recovery_origin: Default::default(),
    });
    settings.phone_notices = Some(NoticeLane {
        channel: Arc::new(RecordingCodeChannel::new()),
        clock: clock.clone(),
        origin: ORIGIN.to_owned(),
    });
    settings.stage_entry = Some(StageEntrySettings {
        sender: Some(email.clone()),
        clock: clock.clone(),
        public_origin: Some(ORIGIN.to_owned()),
        lock_timeout,
        send_deadline: lock_timeout,
    });
    settings.screening = Some(ScreeningSettings {
        upload: Default::default(),
        storage: None,
        gateway: None,
        hash_key: fixture.hash_key.clone(),
        page_key: fixture.page_key.clone(),
        channels: vec![Arc::new(FakeChannel::new(ChannelKind::Whatsapp))],
        secret_keys: Some(Arc::new(screening_support::secret_keys())),
        public_origin: ORIGIN.to_owned(),
        reply_days: 7,
        turn_debounce: Duration::from_secs(1),
        lock_timeout,
    });
    settings.confirmation_mail = Some(ConfirmationMail::new(
        pool.clone(),
        keys.clone(),
        email.clone(),
        ORIGIN.to_owned(),
        clock.clone(),
        lock_timeout,
        lock_timeout,
    ));
    settings.invitation_mail = Some(ats_core::scheduling::booking::delivery::Settings {
        sender: email.clone(),
        public_origin: ORIGIN.to_owned(),
        link_key: ats_core::scheduling::booking::link::SchedulingLinkKey::parse(
            testing::TEST_SCHEDULING_LINK_KEY,
        )
        .expect("scheduling link key"),
        lock_timeout,
        monotonic: Arc::new(std::time::Instant::now),
        messaging: None,
    });
    settings.calendar_sync = Some(ats_core::scheduling::booking::sync::Settings {
        providers: Default::default(),
        keys: None,
        clock: clock.clone(),
        lock_timeout,
    });
    settings.message_mail = Some(ats_core::scheduling::booking::messages::Settings {
        sender: email.clone(),
        public_origin: ORIGIN.to_owned(),
        link_key: ats_core::scheduling::booking::link::SchedulingLinkKey::parse(
            testing::TEST_SCHEDULING_LINK_KEY,
        )
        .expect("scheduling link key"),
        clock: clock.clone(),
        lock_timeout,
        messaging: None,
    });
    settings.reminder_mail = Some(ats_core::scheduling::booking::reminders::Settings {
        sender: email.clone(),
        public_origin: ORIGIN.to_owned(),
        link_key: ats_core::scheduling::booking::link::SchedulingLinkKey::parse(
            testing::TEST_SCHEDULING_LINK_KEY,
        )
        .expect("scheduling link key"),
        seam: Arc::new(ats_core::scheduling::booking::book::DatabaseSeam),
        lock_timeout,
        messaging: None,
    });
    settings.offer_mail = Some(ats_core::offers::delivery::Settings {
        sender: email,
        public_origin: ORIGIN.to_owned(),
        link_key: OfferLinkKey::parse(testing::TEST_OFFER_LINK_KEY).expect("offer link key"),
        digest_keys: keys,
        lock_timeout,
        monotonic: Arc::new(std::time::Instant::now),
        clock: clock.clone(),
    });
    settings.webhooks = Some(WebhookWorkerSettings {
        keys: None,
        transport: Arc::new(
            HttpWebhookTransport::new(webhooks.addresses.clone()).expect("transport"),
        ),
        settings: Arc::new(webhooks),
        lock_timeout,
    });
    settings.resumes = Some(ResumeSettings {
        gateway: fake_gateway(Arc::new(FakeProvider::new()), clock).with_authorization_pool(pool),
        extractor: Arc::new(SandboxExtractor::of_server("unused")),
        images: Arc::new(SandboxExtractor::of_server("unused")),
        lock_timeout,
    });
    settings.interviewer = Arc::new(AvailableInterviewer);
    settings.talent.inprocess_index_poll_seconds = Some(DEFAULT_INDEX_POLL_SECONDS);
    settings
}

/// What the workers' idle connections are doing.
#[derive(Debug, Default, PartialEq, Eq, sqlx::FromRow)]
struct Held {
    /// Listeners of a job's worker: both channels on one connection.
    workers: i64,
    /// Listeners of the shutdown channel alone: the schedulers'.
    schedulers: i64,
    /// Listeners of task changes alone: a worker's second connection.
    second_listeners: i64,
    /// Session advisory locks: one per scheduler.
    locks: i64,
}

async fn held(observer: &PgPool) -> Held {
    sqlx::query_as(
        "SELECT
           count(*) FILTER (WHERE query LIKE 'LISTEN%underway_shutdown%task_change%') AS workers,
           count(*) FILTER (WHERE query LIKE 'LISTEN%underway_shutdown%'
                              AND query NOT LIKE '%task_change%') AS schedulers,
           count(*) FILTER (WHERE query LIKE 'LISTEN%task_change%'
                              AND query NOT LIKE '%underway_shutdown%') AS second_listeners,
           (SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a USING (pid)
             WHERE l.locktype = 'advisory' AND l.granted AND a.state = 'idle'
               AND a.datname = current_database() AND a.application_name = $1) AS locks
         FROM pg_stat_activity
         WHERE datname = current_database() AND application_name = $1 AND state = 'idle'",
    )
    .bind(WORKERS_APPLICATION)
    .fetch_one(observer)
    .await
    .expect("pg_stat_activity")
}

#[tokio::test]
async fn idle_workers_hold_the_connections_that_idle_connections_states() {
    let fixture = Fixture::new().await;
    let files = tempfile::tempdir().expect("tempdir");
    let options = (*fixture.pool.connect_options())
        .clone()
        .application_name(WORKERS_APPLICATION);
    let serving = PgPoolOptions::new()
        .max_connections(2)
        .connect_lazy_with(options);
    let workers = Workers::start_with(serving, every_job(&fixture, files.path()))
        .await
        .expect("start workers");

    let expected = Held {
        workers: i64::from(JOB_WORKERS),
        schedulers: i64::from(SCHEDULERS),
        second_listeners: 0,
        locks: i64::from(SCHEDULERS),
    };
    let mut last = Held::default();
    let settled = tokio::time::timeout(WAIT, async {
        loop {
            last = held(&fixture.pool).await;
            if last == expected {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(settled.is_ok(), "held {last:?}, expected {expected:?}");
    assert_eq!(
        i64::from(IDLE_CONNECTIONS),
        last.workers + last.schedulers + last.locks
    );

    for job in [
        (ATTEMPT_DEADLINE_JOB, false),
        (INTERVIEW_SWEEP_JOB, true),
        (OPT_OUT_NOTICE_JOB, false),
    ] {
        assert!(workers.jobs().contains(&job), "{job:?}");
    }

    workers.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn the_community_interviewer_registers_no_interview_job() {
    let fixture = Fixture::new().await;
    let workers = Workers::start(fixture.pool.clone(), fixture.digest_keys.clone())
        .await
        .expect("start workers");
    assert!(workers.interviews().is_none());
    assert!(
        !workers
            .jobs()
            .iter()
            .any(|(name, _)| name.starts_with("interviews.attempt")
                || [INTERVIEW_SWEEP_JOB, OPT_OUT_NOTICE_JOB].contains(name))
    );
    let queues: i64 =
        sqlx::query_scalar("SELECT count(*) FROM underway.task_queue WHERE name = ANY($1)")
            .bind(vec![
                ATTEMPT_DEADLINE_JOB,
                INTERVIEW_SWEEP_JOB,
                OPT_OUT_NOTICE_JOB,
            ])
            .fetch_one(&fixture.pool)
            .await
            .expect("queues");
    assert_eq!(queues, 0);
    workers.shutdown().await.expect("shutdown");
}
