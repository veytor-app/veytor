//! ATS-002 I3, the notice lane (ADR 0010 section 7) on a real PostgreSQL 17 database: the phone
//! privacy notice of a candidate without an email, its durable deferral, its claim limit and its
//! single provider call.

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::Clock;
use ats_core::ai::clock::ManualClock;
use ats_core::candidates::identity::DigestKeys;
use ats_core::candidates::{CandidateDraft, ValidCandidate, ValidationContext, validate};
use ats_core::country_packs::{CountryCode, NoticeLocale};
use ats_core::db;
use ats_core::email::BoxFuture;
use ats_core::identity::channel::{
    CodeChannel, CodeMessage, CodeSendError, RecordingCodeChannel, Sent,
};
use ats_core::identity::notice::{NoticeLane, Step, process_candidate, sweep_organization};
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId, UserId};
use ats_core::privacy::audit::Actor;
use ats_core::privacy::notice::{self, AuditContext, NoticeOutcome, NoticeStatus, PhoneChannel};
use ats_core::repo;
use ats_core::repo::candidates::CreatedBy;
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use sqlx::PgPool;
use uuid::Uuid;

const ORIGIN: &str = "https://ats.veytor.test";

fn start() -> Timestamp {
    "2026-12-01T10:00:00Z".parse().unwrap()
}

struct World {
    _db: TestDatabase,
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    user: UserId,
    clock: Arc<ManualClock>,
    keys: DigestKeys,
    channel: Arc<RecordingCodeChannel>,
}

async fn world() -> World {
    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "acme").await;
    let user = testing::insert_user(
        &pool,
        org,
        "owner@acme.test",
        ats_core::auth::OrgRole::Owner,
        None,
    )
    .await;
    World {
        _db: db,
        pool,
        org,
        unit,
        user,
        clock: Arc::new(ManualClock::new(start())),
        keys: testing::digest_keys(),
        channel: Arc::new(RecordingCodeChannel::new()),
    }
}

impl World {
    fn lane(&self) -> NoticeLane {
        self.lane_with(self.channel.clone())
    }

    fn lane_with(&self, channel: Arc<dyn CodeChannel>) -> NoticeLane {
        NoticeLane {
            outreach_hash: None,
            channel,
            clock: self.clock.clone(),
            origin: ORIGIN.to_owned(),
            stages: Arc::new(ats_core::queue::NoStageEntry),
        }
    }

    fn now(&self) -> Timestamp {
        self.clock.now()
    }

    fn valid(&self, email: Option<&str>, phone: Option<&str>) -> ValidCandidate {
        validate(
            CandidateDraft {
                full_name: "Ana Souza".to_owned(),
                email: email.map(str::to_owned),
                phone: phone.map(str::to_owned),
                phone_country_code: None,
                tax_id: None,
                linkedin_url: Some(format!(
                    "https://www.linkedin.com/in/ana-{}",
                    Uuid::new_v4().simple()
                )),
                postal_code: None,
                country_code: None,
                locale: None,
            },
            &ValidationContext {
                organization: self.org,
                unit_country: CountryCode::parse("US").unwrap(),
                keys: &self.keys,
            },
        )
        .unwrap()
    }

    /// Creates a candidate and gives it its notice, as the create route does.
    async fn create(&self, email: Option<&str>, phone: Option<&str>) -> CandidateId {
        self.create_with(email, phone, PhoneChannel::Configured)
            .await
    }

    async fn create_with(
        &self,
        email: Option<&str>,
        phone: Option<&str>,
        channel: PhoneChannel,
    ) -> CandidateId {
        let valid = self.valid(email, phone);
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let created = repo::candidates::create(
            &mut tx,
            &self.keys,
            self.unit,
            CandidateId::new(),
            &valid,
            CreatedBy::User(self.user),
            self.now(),
            self.now(),
        )
        .await
        .unwrap();
        notice::on_created(
            &mut tx,
            &self.keys,
            self.unit,
            created.id,
            valid.email.as_deref(),
            if valid.phone.is_some() {
                channel
            } else {
                PhoneChannel::None
            },
            Some(ORIGIN),
            &audit(),
            self.now(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        created.id
    }

    /// Corrects the candidate's phone as the update route does, in one transaction.
    async fn change_phone(&self, id: CandidateId, phone: Option<&str>) {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let stored = repo::candidates::get_for_update(&mut tx, self.unit, id)
            .await
            .unwrap()
            .unwrap()
            .fields()
            .unwrap();
        let changed = ValidCandidate {
            phone: phone.map(|phone| self.valid(None, Some(phone)).phone.unwrap()),
            ..stored.clone()
        };
        repo::candidates::update(
            &mut tx,
            &self.keys,
            self.unit,
            id,
            &changed,
            self.now(),
            start(),
        )
        .await
        .unwrap();
        notice::after_phone_change(
            &mut tx,
            &self.keys,
            self.unit,
            id,
            stored.phone.as_deref(),
            changed.phone.as_deref(),
            changed.email.as_deref(),
            if changed.phone.is_some() {
                PhoneChannel::Configured
            } else {
                PhoneChannel::None
            },
            Some(ORIGIN),
            &audit(),
            self.now(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    async fn state(&self, id: CandidateId) -> notice::NoticeState {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let state = repo::privacy_notice::get(&mut tx, self.unit, id)
            .await
            .unwrap()
            .unwrap();
        tx.commit().await.unwrap();
        state
    }

    /// `outcome/delivery` of each row of the candidate, in alphabetical order.
    async fn rows(&self, id: CandidateId) -> String {
        testing::system_scalar(
            &self.pool,
            &format!(
                "SELECT coalesce(string_agg(outcome || '/' || delivery, ',' ORDER BY outcome || '/' || delivery), '')
                 FROM privacy_notices WHERE candidate_id = '{}'",
                id.as_uuid()
            ),
        )
        .await
        .unwrap_or_default()
    }

    /// Fills the number's `notice` cap for the UTC day of `at`.
    async fn fill_number_cap(&self, id: CandidateId, at: Timestamp) {
        let day: String = at.to_string().chars().take(10).collect();
        testing::system_execute(
            &self.pool,
            &format!(
                "INSERT INTO identity_phone_sends (organization_id, phone_digest, lane, day, sends)
                 SELECT organization_id, phone_digest, 'notice', '{day}'::date, 2
                 FROM candidates WHERE id = '{}'",
                id.as_uuid()
            ),
        )
        .await;
    }

    async fn reservations(&self, id: CandidateId) -> String {
        testing::system_scalar(
            &self.pool,
            &format!(
                "SELECT coalesce(string_agg(coalesce(reserved_day::text, '-'), ',' ORDER BY created_at), '')
                 FROM privacy_notices WHERE candidate_id = '{}'",
                id.as_uuid()
            ),
        )
        .await
        .unwrap_or_default()
    }

    async fn phone_sends(&self, day: &str) -> String {
        testing::system_scalar(
            &self.pool,
            &format!(
                "SELECT coalesce(sum(sends), 0)::text FROM identity_phone_sends
                 WHERE lane = 'notice' AND day = '{day}'::date"
            ),
        )
        .await
        .unwrap_or_default()
    }
}

fn audit() -> AuditContext {
    AuditContext {
        actor: Actor::System,
        trace_id: None,
    }
}

const PHONE: &str = "+14155550101";
const OTHER: &str = "+14155550102";

#[tokio::test]
async fn a_phone_only_record_gets_a_row_and_one_message_that_carries_the_privacy_link_only() {
    let w = world().await;
    let id = w.create(None, Some(PHONE)).await;
    let state = w.state(id).await;
    assert_eq!(state.status, Some(NoticeStatus::Pending));
    assert_eq!(state.outcome, Some(NoticeOutcome::Phone));
    assert_eq!(w.rows(id).await, "pending/pending");

    let report = sweep_organization(&w.pool, &w.lane(), w.org).await.unwrap();
    assert_eq!(report.sent, 1);
    let sent = w.channel.sent();
    assert_eq!(sent.len(), 1);
    let CodeMessage::Notice { link } = &sent[0].message else {
        panic!("the message is a notice");
    };
    assert_eq!(link, &format!("{ORIGIN}/privacy/acme"));
    assert!(!link.contains("Ana"));
    let state = w.state(id).await;
    assert_eq!(state.status, Some(NoticeStatus::Sent));
    assert_eq!(state.outcome, Some(NoticeOutcome::Phone));
    assert_eq!(
        state.address.as_ref().map(|(kind, _)| kind.as_str()),
        Some("phone")
    );
    assert_eq!(w.rows(id).await, "sent/sent");
    // Nothing more to send.
    let again = sweep_organization(&w.pool, &w.lane(), w.org).await.unwrap();
    assert_eq!(again.sent, 0);
    assert_eq!(w.channel.sent().len(), 1);
}

#[tokio::test]
async fn a_record_with_an_email_or_without_a_channel_gets_no_phone_row() {
    let w = world().await;
    let with_email = w.create(Some("ana@example.com"), Some(PHONE)).await;
    assert_eq!(w.rows(with_email).await, "");
    let no_channel = w
        .create_with(None, Some(OTHER), PhoneChannel::Unavailable)
        .await;
    assert_eq!(w.rows(no_channel).await, "");
    let state = w.state(no_channel).await;
    assert_eq!(state.status, Some(NoticeStatus::Undelivered));
    assert_eq!(state.outcome, Some(NoticeOutcome::ChannelUnavailable));
}

#[tokio::test]
async fn a_full_allowance_defers_the_row_and_the_next_day_sends_one_message_and_one_reservation() {
    let w = world().await;
    let id = w.create(None, Some(PHONE)).await;
    w.fill_number_cap(id, w.now()).await;
    let report = sweep_organization(&w.pool, &w.lane(), w.org).await.unwrap();
    assert_eq!(report.deferred, 1);
    assert!(w.channel.sent().is_empty());
    // Immediately after the refusal both columns still read pending, and nothing is reserved.
    assert_eq!(w.rows(id).await, "pending/pending");
    assert_eq!(w.reservations(id).await, "-");

    w.clock.advance(Duration::from_secs(24 * 3600));
    let report = sweep_organization(&w.pool, &w.lane(), w.org).await.unwrap();
    assert_eq!(report.sent, 1);
    assert_eq!(w.channel.sent().len(), 1);
    assert_eq!(w.rows(id).await, "sent/sent");
    assert_eq!(w.reservations(id).await, "2026-12-02");
    assert_eq!(w.phone_sends("2026-12-02").await, "1");
}

#[tokio::test]
async fn two_overlapping_sweeps_make_one_provider_call() {
    let w = world().await;
    let id = w.create(None, Some(PHONE)).await;
    let lane = w.lane();
    let (a, b) = tokio::join!(
        process_candidate(&w.pool, &lane, w.org, id),
        process_candidate(&w.pool, &lane, w.org, id)
    );
    let steps = [a.unwrap(), b.unwrap()];
    assert_eq!(steps.iter().filter(|step| **step == Step::Sent).count(), 1);
    assert_eq!(w.channel.sent().len(), 1);
    assert_eq!(w.phone_sends("2026-12-01").await, "1");
}

#[tokio::test]
async fn a_correction_while_the_row_is_deferred_sends_nothing_to_the_old_number_and_opens_a_new_row()
 {
    let w = world().await;
    let id = w.create(None, Some(PHONE)).await;
    w.fill_number_cap(id, w.now()).await;
    sweep_organization(&w.pool, &w.lane(), w.org).await.unwrap();
    w.change_phone(id, Some(OTHER)).await;
    assert_eq!(w.rows(id).await, "cancelled/pending,pending/pending");
    let report = sweep_organization(&w.pool, &w.lane(), w.org).await.unwrap();
    assert_eq!(report.sent, 1);
    let sent = w.channel.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].destination, OTHER);
    assert_eq!(w.rows(id).await, "cancelled/pending,sent/sent");
}

#[tokio::test]
async fn removing_the_phone_cancels_the_row_and_the_notice_reads_no_address() {
    let w = world().await;
    let id = w.create(None, Some(PHONE)).await;
    w.change_phone(id, None).await;
    assert_eq!(w.rows(id).await, "cancelled/pending");
    let state = w.state(id).await;
    assert_eq!(state.status, Some(NoticeStatus::Undelivered));
    assert_eq!(state.outcome, Some(NoticeOutcome::NoAddress));
    sweep_organization(&w.pool, &w.lane(), w.org).await.unwrap();
    assert!(w.channel.sent().is_empty());
}

#[tokio::test]
async fn an_email_added_while_the_row_is_open_ends_it_and_the_email_takes_the_notice() {
    let w = world().await;
    let id = w.create(None, Some(PHONE)).await;
    {
        let mut tx = testing::tenant_tx(&w.pool, w.org).await;
        let stored = repo::candidates::get_for_update(&mut tx, w.unit, id)
            .await
            .unwrap()
            .unwrap()
            .fields()
            .unwrap();
        let changed = ValidCandidate {
            email: Some("ana@example.com".to_owned()),
            ..stored.clone()
        };
        repo::candidates::update(&mut tx, &w.keys, w.unit, id, &changed, w.now(), start())
            .await
            .unwrap();
        let attempt = notice::after_change(
            &mut tx,
            &w.keys,
            w.unit,
            id,
            None,
            Some("ana@example.com"),
            PhoneChannel::Configured,
            Some(ORIGIN),
            &audit(),
            w.now(),
        )
        .await
        .unwrap();
        assert!(attempt.is_some());
        tx.commit().await.unwrap();
    }
    assert_eq!(w.rows(id).await, "cancelled/pending");
    sweep_organization(&w.pool, &w.lane(), w.org).await.unwrap();
    assert!(w.channel.sent().is_empty());
}

#[tokio::test]
async fn an_ambiguous_call_is_never_retried_and_shows_on_the_candidate() {
    let w = world().await;
    let id = w.create(None, Some(PHONE)).await;
    w.channel.fail_next(CodeSendError::Ambiguous);
    let report = sweep_organization(&w.pool, &w.lane(), w.org).await.unwrap();
    assert_eq!(report.ambiguous, 1);
    assert_eq!(w.rows(id).await, "ambiguous/ambiguous");
    let state = w.state(id).await;
    assert_eq!(state.status, Some(NoticeStatus::Ambiguous));
    assert_eq!(state.outcome, Some(NoticeOutcome::Phone));
    w.clock.advance(Duration::from_secs(24 * 3600));
    sweep_organization(&w.pool, &w.lane(), w.org).await.unwrap();
    assert!(w.channel.sent().is_empty());
}

#[tokio::test]
async fn a_definitive_refusal_is_retried_by_the_next_sweep_up_to_three_attempts() {
    let w = world().await;
    let id = w.create(None, Some(PHONE)).await;
    for _ in 0..3 {
        w.channel.fail_next(CodeSendError::NotSent);
    }
    for _ in 0..3 {
        let report = sweep_organization(&w.pool, &w.lane(), w.org).await.unwrap();
        assert_eq!(report.deferred, 1);
    }
    // The three attempts are spent: the row waits for its claim limit.
    assert_eq!(w.rows(id).await, "pending/failed");
    let report = sweep_organization(&w.pool, &w.lane(), w.org).await.unwrap();
    assert_eq!(report.sent, 0);
    assert!(w.channel.sent().is_empty());
}

#[tokio::test]
async fn a_claim_limit_that_passes_unsent_makes_the_notice_channel_unavailable() {
    let w = world().await;
    let id = w.create(None, Some(PHONE)).await;
    w.fill_number_cap(id, w.now()).await;
    sweep_organization(&w.pool, &w.lane(), w.org).await.unwrap();
    w.clock.advance(Duration::from_secs(31 * 24 * 3600));
    let report = sweep_organization(&w.pool, &w.lane(), w.org).await.unwrap();
    assert_eq!(report.expired, 1);
    assert_eq!(w.rows(id).await, "channel_unavailable/failed");
    let state = w.state(id).await;
    assert_eq!(state.status, Some(NoticeStatus::Undelivered));
    assert_eq!(state.outcome, Some(NoticeOutcome::ChannelUnavailable));
    assert!(w.channel.sent().is_empty());
}

#[tokio::test]
async fn a_late_correction_with_a_full_lane_is_not_expired_at_the_first_sweep_and_reads_overdue() {
    let w = world().await;
    let id = w.create(None, Some(PHONE)).await;
    // The first row ends unsent: the channel was down for the whole window.
    w.clock.advance(Duration::from_secs(40 * 24 * 3600));
    // The correction comes after the legal deadline (creation plus 30 days).
    w.change_phone(id, Some(OTHER)).await;
    w.fill_number_cap(id, w.now()).await;
    let state = w.state(id).await;
    let legal = state.due_at.unwrap();
    assert!(legal < w.now());
    // The first sweep refuses the send: the replacement row is not expired, and the notice reads
    // overdue from the legal deadline, not from the row's window.
    let report = sweep_organization(&w.pool, &w.lane(), w.org).await.unwrap();
    assert_eq!(report.deferred, 1);
    assert_eq!(report.expired, 0);
    assert!(w.state(id).await.is_overdue(w.now()));
    assert!(w.channel.sent().is_empty());
    // A later day, inside the replacement window, sends it.
    w.clock.advance(Duration::from_secs(24 * 3600));
    let report = sweep_organization(&w.pool, &w.lane(), w.org).await.unwrap();
    assert_eq!(report.sent, 1);
    assert_eq!(w.channel.sent().len(), 1);
    assert!(!w.state(id).await.is_overdue(w.now()));
    assert_eq!(w.state(id).await.due_at, Some(legal));
}

#[tokio::test]
async fn a_sent_notice_is_reopened_when_its_covered_phone_is_corrected() {
    let w = world().await;
    let id = w.create(None, Some(PHONE)).await;
    sweep_organization(&w.pool, &w.lane(), w.org).await.unwrap();
    assert_eq!(w.state(id).await.status, Some(NoticeStatus::Sent));
    w.change_phone(id, Some(OTHER)).await;
    let state = w.state(id).await;
    assert_eq!(state.status, Some(NoticeStatus::Pending));
    assert!(state.reopened_at.is_some());
    assert_eq!(w.rows(id).await, "pending/pending,sent/sent");
    sweep_organization(&w.pool, &w.lane(), w.org).await.unwrap();
    let sent = w.channel.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1].destination, OTHER);
}

/// A channel that corrects the candidate's phone while its call is in flight, then reports that
/// it accepted the message: the late outcome must change nothing.
#[derive(Debug)]
struct CorrectsDuringCall {
    world_pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    keys: DigestKeys,
    candidate: std::sync::Mutex<Option<CandidateId>>,
    calls: std::sync::atomic::AtomicUsize,
    clock: Arc<ManualClock>,
}

impl CodeChannel for CorrectsDuringCall {
    fn is_configured(&self, _organization: OrganizationId) -> bool {
        true
    }

    fn send_code(
        &self,
        _organization: OrganizationId,
        _destination: &str,
        _locale: NoticeLocale,
        _message: &CodeMessage,
        _challenge_id: Uuid,
    ) -> BoxFuture<'_, Result<Sent, CodeSendError>> {
        Box::pin(async move {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let id = self.candidate.lock().unwrap().unwrap();
            let mut tx = testing::tenant_tx(&self.world_pool, self.org).await;
            let stored = repo::candidates::get_for_update(&mut tx, self.unit, id)
                .await
                .unwrap()
                .unwrap()
                .fields()
                .unwrap();
            let changed = ValidCandidate {
                phone: Some(OTHER.to_owned()),
                ..stored.clone()
            };
            repo::candidates::update(
                &mut tx,
                &self.keys,
                self.unit,
                id,
                &changed,
                self.clock.now(),
                start(),
            )
            .await
            .unwrap();
            notice::after_phone_change(
                &mut tx,
                &self.keys,
                self.unit,
                id,
                stored.phone.as_deref(),
                Some(OTHER),
                None,
                PhoneChannel::Configured,
                Some(ORIGIN),
                &audit(),
                self.clock.now(),
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
            Ok(Sent)
        })
    }
}

#[tokio::test]
async fn a_correction_committing_after_the_final_check_cannot_recall_the_call_and_its_late_outcome_changes_nothing()
 {
    let w = world().await;
    let id = w.create(None, Some(PHONE)).await;
    let channel = Arc::new(CorrectsDuringCall {
        world_pool: w.pool.clone(),
        org: w.org,
        unit: w.unit,
        keys: w.keys.clone(),
        candidate: std::sync::Mutex::new(Some(id)),
        calls: std::sync::atomic::AtomicUsize::new(0),
        clock: w.clock.clone(),
    });
    process_candidate(&w.pool, &w.lane_with(channel.clone()), w.org, id)
        .await
        .unwrap();
    // The call was made once (the residual of the ADR), and the late outcome wrote nothing: the
    // old row is cancelled, the new number has its own pending row, the notice is not `sent`.
    assert_eq!(channel.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(w.rows(id).await, "cancelled/claimed,pending/pending");
    let state = w.state(id).await;
    assert_eq!(state.status, Some(NoticeStatus::Pending));
    assert_eq!(state.outcome, Some(NoticeOutcome::Phone));
}

#[tokio::test]
async fn an_erasure_deletes_the_rows_and_a_notice_for_an_erased_candidate_is_never_claimed() {
    let w = world().await;
    let id = w.create(None, Some(PHONE)).await;
    testing::system_execute(
        &w.pool,
        &format!(
            "DELETE FROM privacy_notices WHERE candidate_id = '{}'",
            id.as_uuid()
        ),
    )
    .await;
    let report = sweep_organization(&w.pool, &w.lane(), w.org).await.unwrap();
    assert_eq!(report.sent, 0);
    assert!(w.channel.sent().is_empty());
}

#[tokio::test]
async fn imported_notice_uses_the_phone_lane_when_email_cannot_be_routed() {
    use ats_core::repo::outreach::{self, notice as backstop};
    let w = world().await;
    let (id, due, input, configured, sender) = imported_worker(&w).await;
    let mut worker = configured.clone();
    worker.email = None;
    worker.links = None;
    w.fill_number_cap(id, w.now()).await;
    worker.deliver(input).await.unwrap();
    assert!(w.channel.sent().is_empty());
    configured.deliver(input).await.unwrap();
    assert!(sender.sent().is_empty());
    assert!(w.channel.sent().is_empty());
    w.clock.advance(std::time::Duration::from_secs(86400));
    worker.deliver(input).await.unwrap();
    worker.deliver(input).await.unwrap();
    assert_eq!(w.channel.sent().len(), 1);
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    let marker = outreach::profile(&mut tx, w.unit, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(marker.via.as_deref(), Some("notice_phone"));
    assert_eq!(marker.address_kind.as_deref(), Some("phone"));
    assert_eq!(
        backstop::gate(&mut tx, id, &w.keys).await.unwrap(),
        backstop::Gate::Given
    );
    tx.commit().await.unwrap();

    w.clock.set(
        due.checked_add(jiff::SignedDuration::from_hours(1))
            .unwrap(),
    );
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    let current = repo::candidates::get_for_update(&mut tx, w.unit, id)
        .await
        .unwrap()
        .unwrap();
    let stored = current.fields().unwrap();
    let changed = ValidCandidate {
        phone: Some(OTHER.into()),
        email: None,
        ..stored.clone()
    };
    use ats_core::candidates::{
        Activity,
        write::{self, Change, Controller, Writer},
    };
    write::update(
        &mut tx,
        &Writer {
            keys: &w.keys,
            unit: w.unit,
            actor: ats_core::privacy::audit::Actor::User(w.user),
            trace_id: None,
            at: w.now(),
            code_channel: true,
            email: false,
            public_origin: Some(ORIGIN),
            deliver_notice: None,
        },
        Change {
            current: &current,
            stored: &stored,
            fields: &changed,
            preferences: None,
            controller: Controller {
                country_code: "US",
                retention_days: None,
            },
            activity: Activity::Keep,
            resumes: None,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let pending = w.state(id).await;
    assert_eq!(pending.due_at, Some(due));
    assert!(pending.is_overdue(w.now()));
    worker.deliver(input).await.unwrap();
    assert_eq!(w.channel.sent().len(), 2);
    assert_eq!(w.channel.sent()[1].destination, OTHER);
    assert_eq!(w.state(id).await.due_at, Some(due));
    assert_eq!(w.state(id).await.status, Some(NoticeStatus::Sent));
}

async fn imported_worker(
    w: &World,
) -> (
    CandidateId,
    Timestamp,
    repo::outreach::notice::Input,
    repo::outreach::notice::Backstop,
    Arc<ats_core::email::RecordingEmailSender>,
) {
    use ats_core::repo::outreach::{self, Facts, ProfileWrite, notice as backstop};
    let id = w.create(Some("ana@example.com"), Some(PHONE)).await;
    let due = ats_core::outreach::notice_deadline(w.now());
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    repo::privacy_notice::put(
        &mut tx,
        w.unit,
        id,
        &notice::NoticeState {
            status: Some(NoticeStatus::Pending),
            due_at: Some(due),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    outreach::save_profile(
        &mut tx,
        w.unit,
        id,
        ProfileWrite {
            facts: &Facts::default(),
            basis: None,
            due_at: Some(due),
            by: CreatedBy::User(w.user),
            at: w.now(),
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let mut lane = w.lane();
    lane.outreach_hash = Some(testing::screening_hash_key());
    let worker = backstop::Backstop {
        pool: w.pool.clone(),
        clock: w.clock.clone(),
        email: None,
        links: None,
        hash: lane.outreach_hash.clone(),
        domain: None,
        phone: Some(lane),
        stages: Arc::new(ats_core::queue::NoStageEntry),
    };
    let input = backstop::Input {
        organization_id: w.org.as_uuid(),
        candidate_id: id.as_uuid(),
    };
    w.clock.set(
        due.checked_sub(jiff::SignedDuration::from_hours(168))
            .unwrap(),
    );
    let sender = Arc::new(ats_core::email::RecordingEmailSender::new());
    let mut configured = worker.clone();
    configured.email = Some(notice::Dispatcher {
        pool: w.pool.clone(),
        clock: w.clock.clone(),
        sender: sender.clone(),
        keys: w.keys.clone(),
        public_origin: ORIGIN.into(),
        trusted_origins: vec![],
        recovery_origin: None,
    });
    configured.links = ats_core::outreach::keys::LinkKeys::from_lookup(&|name| match name {
        "OUTREACH_LINK_KEY_ID" => Some("k1".into()),
        "OUTREACH_LINK_KEY" => Some("AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=".into()),
        _ => None,
    })
    .unwrap();
    configured.domain = Some("example.org".into());

    (id, due, input, configured, sender)
}

#[tokio::test]
async fn imported_notice_signed_bounce_before_or_after_acceptance_uses_one_phone_delivery() {
    use ats_core::outreach::inbound_email::{InboundEmailEvent, InboundEmailSource};
    use ats_core::repo::outreach::notice as backstop;
    for first in [true, false] {
        let w = world().await;
        let (id, due, input, worker, sender) = imported_worker(&w).await;
        let bounce = async || {
            let sent = sender.sent();
            assert_eq!(sent.len(), 1);
            let relay = testing::FakeInboundEmail {
                events: vec![InboundEmailEvent::Bounce {
                    original_message_id: sent[0].message_id.clone(),
                    recipient: "ana@example.com".into(),
                    permanent: true,
                }],
            };
            assert!(relay.verify(Some(b"fixture"), b""));
            backstop::receive(
                &w.pool,
                worker.links.as_ref().unwrap(),
                worker.hash.as_ref().unwrap(),
                relay.parse(b"").unwrap(),
                w.now(),
            )
            .await
            .unwrap();
        };
        worker
            .deliver_with_hook(input, async |point| {
                if first && point == backstop::DeliveryBoundary::ProviderResult {
                    bounce().await;
                }
            })
            .await
            .unwrap();
        if !first {
            assert_eq!(w.state(id).await.status, Some(NoticeStatus::Sent));
            w.clock.set(
                due.checked_add(jiff::SignedDuration::from_hours(1))
                    .unwrap(),
            );
            bounce().await;
        }
        let mut tx = testing::tenant_tx(&w.pool, w.org).await;
        assert_eq!(
            backstop::gate(&mut tx, id, &w.keys).await.unwrap(),
            backstop::Gate::Pending
        );
        tx.commit().await.unwrap();
        worker.deliver(input).await.unwrap();
        worker.deliver(input).await.unwrap();
        assert_eq!(sender.sent().len(), 1);
        assert_eq!(w.channel.sent().len(), 1, "before acceptance: {first}");
        assert_eq!(w.channel.sent()[0].destination, PHONE);
        let mut tx = testing::tenant_tx(&w.pool, w.org).await;
        let marker = repo::outreach::profile(&mut tx, w.unit, id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(marker.due_at, Some(due));
        assert_eq!(marker.via.as_deref(), Some("notice_phone"));
        assert_eq!(
            backstop::gate(&mut tx, id, &w.keys).await.unwrap(),
            backstop::Gate::Given
        );
        tx.commit().await.unwrap();
    }
}

/// ATS-009 §6.7 steps 1, 2 and 10: a bounce of one address never blocks another one.
#[tokio::test]
async fn imported_notice_sends_to_a_new_email_after_the_old_one_bounced_and_the_phone_was_removed()
{
    use ats_core::candidates::{
        Activity,
        write::{self, Change, Controller, Writer},
    };
    use ats_core::repo::outreach::notice as backstop;
    let w = world().await;
    let (id, _, input, worker, sender) = imported_worker(&w).await;
    worker.deliver(input).await.unwrap();
    backstop::bounce_at(
        &w.pool,
        worker.links.as_ref().unwrap(),
        worker.hash.as_ref().unwrap(),
        &sender.sent()[0].message_id,
        "ana@example.com",
        w.now(),
    )
    .await
    .unwrap();
    worker.deliver(input).await.unwrap();
    assert_eq!(w.channel.sent().len(), 1);

    for (email, phone) in [
        (Some("b@example.com"), Some(PHONE)),
        (Some("b@example.com"), None),
    ] {
        let mut tx = testing::tenant_tx(&w.pool, w.org).await;
        let current = repo::candidates::get_for_update(&mut tx, w.unit, id)
            .await
            .unwrap()
            .unwrap();
        let stored = current.fields().unwrap();
        let changed = ValidCandidate {
            email: email.map(str::to_owned),
            phone: phone.map(str::to_owned),
            ..stored.clone()
        };
        write::update(
            &mut tx,
            &Writer {
                keys: &w.keys,
                unit: w.unit,
                actor: ats_core::privacy::audit::Actor::User(w.user),
                trace_id: None,
                at: w.now(),
                code_channel: true,
                email: true,
                public_origin: Some(ORIGIN),
                deliver_notice: None,
            },
            Change {
                current: &current,
                stored: &stored,
                fields: &changed,
                preferences: None,
                controller: Controller {
                    country_code: "US",
                    retention_days: None,
                },
                activity: Activity::Keep,
                resumes: None,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    worker.deliver(input).await.unwrap();

    assert_eq!(sender.sent().len(), 2, "{:?}", w.state(id).await.status);
    assert_eq!(sender.sent()[1].email.to()[0].address(), "b@example.com");
    assert_eq!(w.state(id).await.status, Some(NoticeStatus::Sent));
}

#[tokio::test]
async fn imported_notice_expired_fallback_sets_no_phone_claim() {
    let w = world().await;
    let (id, due, input, mut worker, sender) = imported_worker(&w).await;
    worker.email = None;
    w.clock.set(due);
    worker.deliver(input).await.unwrap();
    assert!(sender.sent().is_empty());
    assert!(w.channel.sent().is_empty());
    assert_eq!(w.rows(id).await, "");
    let state = w.state(id).await;
    assert_eq!(state.status, Some(NoticeStatus::Undelivered));
    assert_eq!(
        state.outcome,
        Some(notice::NoticeOutcome::ChannelUnavailable)
    );
    assert!(state.is_overdue(due));
    assert!(!state.is_overdue(due.checked_sub(jiff::SignedDuration::from_secs(1)).unwrap()));
}
