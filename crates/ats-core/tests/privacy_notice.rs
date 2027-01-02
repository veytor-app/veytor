//! ATS-002 I1 criterion 9 and the folded-in follow-up of spec PR #98 (consent spec §7.12, ADR 0010
//! §7) on a real PostgreSQL 17 database: the privacy notice of a candidate whose data was not
//! collected from them. Each attempt is claimed before the provider is called, bound to the
//! address it went to only on acceptance, and settled under the candidate's lock.

mod email_support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ats_core::ai::clock::ManualClock;
use ats_core::candidates::identity::{DigestKeys, ProofKind};
use ats_core::candidates::{CandidateDraft, ValidCandidate, ValidationContext, validate};
use ats_core::country_packs::CountryCode;
use ats_core::db;
use ats_core::email::{
    EmailError, EmailSender, Mailbox, OutboundEmail, RecordingEmailSender, SentEmail, SmtpSender,
    SmtpSettings, SmtpTls,
};
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId, UserId};
use ats_core::privacy::audit::{Actor, ReceivedVia};
use ats_core::privacy::notice::{
    self, AuditContext, Dispatched, Dispatcher, NoticeOutcome, NoticeStatus, RecordError,
};
use ats_core::repo;
use ats_core::repo::candidates::CreatedBy;
use ats_core::storage::BoxFuture;
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use sqlx::PgPool;
use tokio::sync::Notify;
use uuid::Uuid;

const ORIGIN: &str = "https://ats.veytor.test";
const PEER_ORIGIN: &str = "https://peer.veytor.test";
const RECOVERY_ORIGIN: &str = "https://recovery.veytor.test";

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
    }
}

fn candidate(w: &World, email: Option<&str>, phone: Option<&str>) -> ValidCandidate {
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
            country_code: None,
            locale: None,
            postal_code: None,
        },
        &ValidationContext {
            organization: w.org,
            unit_country: CountryCode::parse("US").unwrap(),
            keys: &w.keys,
        },
    )
    .unwrap()
}

fn audit_context() -> AuditContext {
    AuditContext {
        actor: Actor::System,
        trace_id: None,
    }
}

/// Creates a candidate and gives it its notice state, as the create route does. Returns the ID
/// and the attempt to send.
async fn create(
    w: &World,
    email: Option<&str>,
    phone: Option<&str>,
) -> (CandidateId, Option<Uuid>) {
    create_at(w, email, phone, start()).await
}

async fn create_at(
    w: &World,
    email: Option<&str>,
    phone: Option<&str>,
    now: Timestamp,
) -> (CandidateId, Option<Uuid>) {
    let valid = candidate(w, email, phone);
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    let created = repo::candidates::create(
        &mut tx,
        &ats_core::testing::digest_keys(),
        w.unit,
        CandidateId::new(),
        &valid,
        CreatedBy::User(w.user),
        now,
        now,
    )
    .await
    .unwrap();
    let attempt = notice::on_created(
        &mut tx,
        &w.keys,
        w.unit,
        created.id,
        valid.email.as_deref(),
        valid.phone.is_some(),
        Some(ORIGIN),
        &audit_context(),
        now,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    (created.id, attempt)
}

/// Changes the candidate's email as the update route does, in one transaction.
async fn change_email(w: &World, id: CandidateId, email: Option<&str>) -> Option<Uuid> {
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    let stored = repo::candidates::get_for_update(&mut tx, w.unit, id)
        .await
        .unwrap()
        .unwrap()
        .fields()
        .unwrap();
    let changed = ValidCandidate {
        email: email.map(str::to_owned),
        ..stored.clone()
    };
    repo::candidates::update(
        &mut tx,
        &ats_core::testing::digest_keys(),
        w.unit,
        id,
        &changed,
        w.clock.now_for_tests(),
        start(),
    )
    .await
    .unwrap();
    let attempt = notice::after_change(
        &mut tx,
        &w.keys,
        w.unit,
        id,
        stored.email.as_deref(),
        email,
        stored.phone.is_some(),
        Some(ORIGIN),
        &audit_context(),
        w.clock.now_for_tests(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    attempt
}

trait ClockNow {
    fn now_for_tests(&self) -> Timestamp;
}

impl ClockNow for Arc<ManualClock> {
    fn now_for_tests(&self) -> Timestamp {
        ats_core::ai::Clock::now(self.as_ref())
    }
}

async fn state(w: &World, id: CandidateId) -> notice::NoticeState {
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    let state = repo::privacy_notice::get(&mut tx, w.unit, id)
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    state
}

fn dispatcher(w: &World, sender: Arc<dyn EmailSender>) -> Dispatcher {
    Dispatcher {
        pool: w.pool.clone(),
        keys: w.keys.clone(),
        sender,
        clock: w.clock.clone(),
        public_origin: ORIGIN.to_owned(),
        trusted_origins: Vec::new(),
        recovery_origin: None,
    }
}

fn digest_of(w: &World, email: &str) -> ats_core::candidates::identity::Digest {
    w.keys.proof_key_digest(w.org, ProofKind::Email, email)
}

/// The text of every message the provider accepted, with its recipient.
fn recipients(sender: &RecordingEmailSender) -> Vec<String> {
    sender
        .sent()
        .iter()
        .map(|sent| sent.email.to()[0].address().to_owned())
        .collect()
}

#[tokio::test]
async fn the_first_attempt_is_pending_until_the_provider_accepts_and_then_binds_the_address() {
    let w = world().await;
    let (id, attempt) = create(&w, Some("ana@example.com"), None).await;
    let attempt = attempt.expect("an attempt to send");
    let before = state(&w, id).await;
    assert_eq!(before.status, Some(NoticeStatus::Pending));
    assert!(before.address.is_none());

    let sender = Arc::new(RecordingEmailSender::new());
    let d = dispatcher(&w, sender.clone());
    let outcome = d
        .dispatch(w.org, w.unit, id, Some(attempt), None)
        .await
        .unwrap();
    assert_eq!(outcome, Dispatched::Sent);
    assert_eq!(recipients(&sender), ["ana@example.com"]);
    let after = state(&w, id).await;
    assert_eq!(after.status, Some(NoticeStatus::Sent));
    assert_eq!(after.outcome, Some(NoticeOutcome::Email));
    assert_eq!(
        after.address,
        Some(("email".to_owned(), digest_of(&w, "ana@example.com")))
    );
    assert!(after.attempt.is_none() && after.claim.is_none());
    assert_eq!(after.due_at, before.due_at, "the deadline never moves");
    // The email carries the notice and a portal link that works once.
    let body = sender.sent()[0].email.text_body().to_owned();
    assert!(body.contains("/privacy/acme/open#token="), "{body}");
    // The trail holds the closed outcome, no address and no digest.
    let trail = testing::snapshot(&w.pool, "audit_logs").await.join("\n");
    assert!(trail.contains("privacy_notice.sent"), "{trail}");
    assert!(!trail.contains("ana@example.com"), "{trail}");
}

#[tokio::test]
async fn notice_claim_and_settlement_override_a_repeatable_read_role_default() {
    let mut w = world().await;
    let (id, attempt) = create(&w, Some("repeatable@example.com"), None).await;
    let database = w._db.name();
    sqlx::query(&format!(
        r#"ALTER ROLE CURRENT_USER IN DATABASE "{database}" SET default_transaction_isolation TO 'repeatable read'"#
    ))
    .execute(&w.pool)
    .await
    .unwrap();
    sqlx::raw_sql(
        "CREATE FUNCTION assert_notice_write_isolation() RETURNS trigger LANGUAGE plpgsql AS $$
         DECLARE actual text;
         BEGIN
             SHOW transaction_isolation INTO actual;
             IF actual <> 'read committed' THEN
                 RAISE EXCEPTION 'expected read committed, got %', actual;
             END IF;
             RETURN NEW;
         END;
         $$;
         CREATE TRIGGER notice_write_isolation BEFORE UPDATE OF privacy_notice_claim_id ON candidates
             FOR EACH ROW EXECUTE FUNCTION assert_notice_write_isolation();",
    )
    .execute(&w.pool)
    .await
    .unwrap();
    w.pool.close().await;
    w.pool = db::connect(&w._db.settings()).await.unwrap();
    let default: String = sqlx::query_scalar("SHOW default_transaction_isolation")
        .fetch_one(&w.pool)
        .await
        .unwrap();
    assert_eq!(default, "repeatable read");

    let sender = Arc::new(RecordingEmailSender::new());
    let outcome = dispatcher(&w, sender.clone())
        .dispatch(w.org, w.unit, id, attempt, None)
        .await
        .unwrap();
    assert_eq!(outcome, Dispatched::Sent);
    assert_eq!(recipients(&sender), ["repeatable@example.com"]);
    assert_eq!(state(&w, id).await.status, Some(NoticeStatus::Sent));
}

#[tokio::test]
async fn overlapping_dispatches_of_one_attempt_make_one_provider_call() {
    // The task a write queues and the daily sweep both reach the same attempt while the first
    // provider call is still in flight.
    struct Gate {
        calls: AtomicUsize,
        body: Mutex<String>,
        entered: Notify,
        release: Notify,
    }
    impl EmailSender for Gate {
        fn send(&self, email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                *self.body.lock().unwrap() = email.text_body().to_owned();
                self.entered.notify_one();
                self.release.notified().await;
                Ok(SentEmail {
                    message_id: "m@ats.veytor.test".to_owned(),
                })
            })
        }
    }
    let w = world().await;
    let (id, attempt) = create(&w, Some("ana@example.com"), None).await;
    let gate = Arc::new(Gate {
        calls: AtomicUsize::new(0),
        body: Mutex::default(),
        entered: Notify::new(),
        release: Notify::new(),
    });
    let d = Arc::new(dispatcher(&w, gate.clone()));
    let job = ats_core::privacy::jobs::deliver_notice_job(d.as_ref().clone())
        .await
        .unwrap();
    let mut peer = d.as_ref().clone();
    peer.public_origin = PEER_ORIGIN.to_owned();
    peer.trusted_origins.push(ORIGIN.to_owned());
    let peer_job = ats_core::privacy::jobs::deliver_notice_job(peer)
        .await
        .unwrap();
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    ats_core::privacy::jobs::enqueue_notice(&job, &mut tx, w.unit, id, attempt.unwrap())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let worker = peer_job.start();
    tokio::time::timeout(Duration::from_secs(5), gate.entered.notified())
        .await
        .expect("the queued attempt reached the provider");
    // The sweep and a second dispatch find the claim and make no call.
    assert_eq!(
        d.dispatch(w.org, w.unit, id, attempt, None).await.unwrap(),
        Dispatched::Skipped
    );
    let report = notice::sweep(&d, w.org).await.unwrap();
    assert_eq!(
        report.skipped + report.sent,
        0,
        "the claimed notice is not listed: {report:?}"
    );
    assert_eq!(gate.calls.load(Ordering::SeqCst), 1);
    assert!(state(&w, id).await.claim.is_some());
    gate.release.notify_one();
    worker.shutdown().await.unwrap();
    assert_eq!(gate.calls.load(Ordering::SeqCst), 1);
    assert_eq!(state(&w, id).await.status, Some(NoticeStatus::Sent));
    let body = gate.body.lock().unwrap();
    assert!(body.contains("https://ats.veytor.test/privacy/acme/open#token="));
    assert!(!body.contains(PEER_ORIGIN));
}

#[tokio::test]
async fn a_sweep_interrupted_by_a_worker_deadline_does_not_restart_at_rejected_notices() {
    struct InterruptedSender(Notify);
    impl EmailSender for InterruptedSender {
        fn send(&self, email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
            Box::pin(async move {
                if email.to()[0].address() == "first@example.com" {
                    return Err(EmailError::Rejected {
                        permanent: false,
                        cause: ats_core::email::RejectionCause::Other,
                    });
                }
                self.0.notify_one();
                std::future::pending().await
            })
        }
    }

    let w = world().await;
    let (first, _) = create_at(&w, Some("first@example.com"), None, w.clock.now_for_tests()).await;
    w.clock.advance(Duration::from_secs(1));
    let (interrupted, _) = create_at(
        &w,
        Some("interrupted@example.com"),
        None,
        w.clock.now_for_tests(),
    )
    .await;
    w.clock.advance(Duration::from_secs(1));
    let (later, _) = create_at(&w, Some("later@example.com"), None, w.clock.now_for_tests()).await;
    let sender = Arc::new(InterruptedSender(Notify::new()));
    let dispatcher = dispatcher(&w, sender.clone());
    let run = tokio::spawn({
        let dispatcher = dispatcher.clone();
        let org = w.org;
        async move { notice::sweep(&dispatcher, org).await }
    });
    tokio::time::timeout(Duration::from_secs(5), sender.0.notified())
        .await
        .unwrap();
    run.abort(); // Underway cancels the in-flight future at its deadline.
    assert!(run.await.unwrap_err().is_cancelled());
    let rejected = state(&w, first).await;
    assert!(rejected.claim.is_none());
    assert!(state(&w, interrupted).await.claim.is_some());

    let recording = Arc::new(RecordingEmailSender::default());
    let mut resumed = dispatcher;
    resumed.sender = recording.clone();
    let report = notice::sweep(&resumed, w.org).await.unwrap();
    assert_eq!(report.sent, 2);
    assert_eq!(
        recipients(&recording),
        ["later@example.com", "first@example.com"]
    );
    let delivered = state(&w, first).await;
    assert_eq!(delivered.due_at, rejected.due_at);
    assert_eq!(
        recording.sent()[1].email.idempotency_key().as_str(),
        format!("privacy_notice.{}", rejected.attempt.unwrap().id),
    );
    assert_eq!(state(&w, later).await.status, Some(NoticeStatus::Sent));
}

#[tokio::test]
async fn an_smtp_failure_before_the_body_retries_the_same_attempt() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let socket = smtp_to_data(socket).await;
        drop(socket); // The relay did not approve DATA or receive any body.

        let (socket, _) = listener.accept().await.unwrap();
        let mut stalled = smtp_to_data(socket).await;
        let mut line = String::new();
        assert_eq!(stalled.read_line(&mut line).await.unwrap(), 0);

        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = smtp_to_data(socket).await;
        socket
            .get_mut()
            .write_all(b"354 Enter mail\r\n")
            .await
            .unwrap();
        let accepted = smtp_body(&mut socket).await;
        socket
            .get_mut()
            .write_all(b"250 Accepted\r\n")
            .await
            .unwrap();
        // Withhold the QUIT reply. Acceptance must settle before the connection closes.
        let mut rest = String::new();
        while socket.read_line(&mut rest).await.unwrap() != 0 {
            rest.clear();
        }
        accepted
    });
    let w = world().await;
    let (id, attempt) = create(&w, Some("ana@example.com"), None).await;
    let sender = SmtpSender::new(
        &SmtpSettings {
            host: "127.0.0.1".to_owned(),
            port,
            tls: SmtpTls::None,
            credentials: None,
            timeout: Duration::from_secs(2),
        },
        Mailbox::new("notices@example.com").unwrap(),
    )
    .unwrap();
    let d = dispatcher(&w, Arc::new(sender));
    let before = state(&w, id).await;
    assert_eq!(
        d.dispatch(w.org, w.unit, id, attempt, None).await.unwrap(),
        Dispatched::Retry
    );
    let pending = state(&w, id).await;
    assert_eq!(pending.status, Some(NoticeStatus::Pending));
    assert_eq!(pending.attempt, before.attempt);
    assert_eq!(pending.due_at, before.due_at);
    assert!(pending.claim.is_none());

    assert_eq!(
        tokio::time::timeout(
            Duration::from_secs(5),
            d.dispatch(w.org, w.unit, id, attempt, None)
        )
        .await
        .expect("the SMTP exchange is bounded after connecting")
        .unwrap(),
        Dispatched::Retry,
    );
    assert_eq!(state(&w, id).await, pending);
    let report = tokio::time::timeout(Duration::from_secs(5), notice::sweep(&d, w.org))
        .await
        .expect("the sweep did not wait for QUIT")
        .unwrap();
    assert_eq!(report.sent, 1);
    let accepted = server.await.unwrap();
    let attempt_id = attempt.unwrap();
    assert!(accepted.contains(&format!("Message-ID: <{}@", attempt_id.simple())));
    assert!(accepted.contains(&format!("privacy_notice.{attempt_id}")));
    assert_eq!(state(&w, id).await.status, Some(NoticeStatus::Sent));
}

async fn smtp_to_data(
    socket: tokio::net::TcpStream,
) -> tokio::io::BufReader<tokio::net::TcpStream> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let mut socket = BufReader::new(socket);
    socket
        .get_mut()
        .write_all(b"220 local ESMTP\r\n")
        .await
        .unwrap();
    let mut line = String::new();
    loop {
        line.clear();
        assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
        if line == "DATA\r\n" {
            return socket;
        }
        assert!(
            line.starts_with("EHLO ")
                || line.starts_with("MAIL FROM:")
                || line.starts_with("RCPT TO:")
        );
        socket.get_mut().write_all(b"250 OK\r\n").await.unwrap();
    }
}

async fn smtp_body(socket: &mut tokio::io::BufReader<tokio::net::TcpStream>) -> String {
    use tokio::io::AsyncBufReadExt;
    let mut message = String::new();
    let mut line = String::new();
    loop {
        line.clear();
        assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
        if line == ".\r\n" {
            return message;
        }
        message.push_str(&line);
    }
}

#[tokio::test]
async fn an_acceptance_with_a_lost_reply_is_ambiguous_and_is_never_sent_again() {
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = smtp_to_data(socket).await;
        socket
            .get_mut()
            .write_all(b"354 Enter mail\r\n")
            .await
            .unwrap();
        // Accept the full message, then close before sending its final SMTP reply.
        smtp_body(&mut socket).await
    });
    let w = world().await;
    let (id, attempt) = create(&w, Some("ana@example.com"), None).await;
    let sender = SmtpSender::new(
        &SmtpSettings {
            host: "127.0.0.1".to_owned(),
            port,
            tls: SmtpTls::None,
            credentials: None,
            timeout: Duration::from_secs(2),
        },
        Mailbox::new("notices@example.com").unwrap(),
    )
    .unwrap();
    let d = dispatcher(&w, Arc::new(sender));
    assert_eq!(
        d.dispatch(w.org, w.unit, id, attempt, None).await.unwrap(),
        Dispatched::Uncertain
    );
    let accepted = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("the test SMTP server received the message")
        .unwrap();
    let attempt_id = attempt.expect("an attempt to send");
    assert!(accepted.contains(&format!("Message-ID: <{}@", attempt_id.simple())));
    assert!(accepted.contains(&format!("privacy_notice.{attempt_id}")));
    let ambiguous = state(&w, id).await;
    assert_eq!(ambiguous.status, Some(NoticeStatus::Ambiguous));
    assert!(
        ambiguous.address.is_none(),
        "an uncertain send binds no address"
    );
    assert!(ambiguous.claim.is_none());
    // The sweep never retries it, and staff see it as owed.
    let report = notice::sweep(&d, w.org).await.unwrap();
    assert_eq!(report, notice::SweepReport::default());
    assert_eq!(
        d.dispatch(w.org, w.unit, id, attempt, None).await.unwrap(),
        Dispatched::Skipped,
    );
    assert!(ambiguous.is_overdue(start() + Duration::from_secs(31 * 86400)));
    // Staff give the notice another way and record it.
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    repo::candidates::get_for_update(&mut tx, w.unit, id)
        .await
        .unwrap();
    let recorded = notice::record(
        &mut tx,
        w.unit,
        id,
        ReceivedVia::PhoneCall,
        start(),
        &audit_context(),
        start(),
        &ats_core::queue::NoStageEntry,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(recorded.status, Some(NoticeStatus::Recorded));
    assert_eq!(recorded.outcome, Some(NoticeOutcome::PhoneCall));
    // A second record is refused.
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    repo::candidates::get_for_update(&mut tx, w.unit, id)
        .await
        .unwrap();
    let again = notice::record(
        &mut tx,
        w.unit,
        id,
        ReceivedVia::Letter,
        start(),
        &audit_context(),
        start(),
        &ats_core::queue::NoStageEntry,
    )
    .await;
    assert!(matches!(again, Err(RecordError::AlreadyGiven)));
}

#[tokio::test]
async fn a_failing_provider_leaves_the_notice_pending_and_the_next_sweep_sends_the_same_attempt() {
    let w = world().await;
    let (id, attempt) = create(&w, Some("ana@example.com"), None).await;
    let sender = Arc::new(RecordingEmailSender::new());
    sender.fail_next(EmailError::Rejected {
        permanent: false,
        cause: ats_core::email::RejectionCause::Other,
    });
    let d = dispatcher(&w, sender.clone());
    assert_eq!(
        d.dispatch(w.org, w.unit, id, attempt, None).await.unwrap(),
        Dispatched::Retry
    );
    let pending = state(&w, id).await;
    assert_eq!(pending.status, Some(NoticeStatus::Pending));
    assert!(
        pending.address.is_none(),
        "no covered address after a failure"
    );
    assert!(pending.claim.is_none());
    assert_eq!(pending.attempt.as_ref().map(|a| a.id), attempt);
    let mut peer = dispatcher(&w, sender.clone());
    peer.public_origin = PEER_ORIGIN.to_owned();
    peer.trusted_origins.push(ORIGIN.to_owned());
    let report = notice::sweep(&peer, w.org).await.unwrap();
    assert_eq!(report.sent, 1, "{report:?}");
    let sent = state(&w, id).await;
    assert_eq!(sent.status, Some(NoticeStatus::Sent));
    assert_eq!(recipients(&sender), ["ana@example.com"]);
    let messages = sender.sent();
    let body = messages[0].email.text_body();
    assert!(body.contains("https://ats.veytor.test/privacy/acme/open#token="));
    assert!(!body.contains(PEER_ORIGIN));
}

#[tokio::test]
async fn an_attempt_needs_a_valid_origin_allowed_by_the_dispatcher() {
    let w = world().await;
    let (id, attempt) = create(&w, Some("ana@example.com"), None).await;
    let sender = Arc::new(RecordingEmailSender::new());
    let mut d = dispatcher(&w, sender.clone());
    d.recovery_origin = Some(RECOVERY_ORIGIN.to_owned());
    d.trusted_origins.push(RECOVERY_ORIGIN.to_owned());

    let mut notice = state(&w, id).await;
    for origin in [
        None,
        Some("https://ats.veytor.test/redirect"),
        Some(PEER_ORIGIN),
    ] {
        notice.attempt.as_mut().unwrap().origin = origin.map(str::to_owned);
        let mut tx = testing::tenant_tx(&w.pool, w.org).await;
        repo::candidates::get_for_update(&mut tx, w.unit, id)
            .await
            .unwrap()
            .unwrap();
        repo::privacy_notice::put(&mut tx, w.unit, id, &notice)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        assert_eq!(
            d.dispatch(w.org, w.unit, id, attempt, None).await.unwrap(),
            Dispatched::Skipped
        );
        assert_eq!(
            notice::sweep(&d, w.org).await.unwrap(),
            notice::SweepReport::default()
        );
        assert!(sender.sent().is_empty());
        assert_eq!(state(&w, id).await, notice);
    }
}

#[derive(Default)]
struct DelayFirstAcceptance {
    inner: RecordingEmailSender,
    entered: Notify,
    release: Notify,
    calls: AtomicUsize,
}

impl EmailSender for DelayFirstAcceptance {
    fn send(&self, email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
        Box::pin(async move {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                self.entered.notify_one();
                self.release.notified().await;
            }
            self.inner.send(email).await
        })
    }
}

#[tokio::test]
async fn a_correction_before_the_acceptance_gives_the_notice_to_the_corrected_address_and_the_late_acceptance_writes_nothing()
 {
    let w = world().await;
    let (id, attempt) = create(&w, Some("typo@example.com"), None).await;
    let gate = Arc::new(DelayFirstAcceptance::default());
    let d = Arc::new(dispatcher(&w, gate.clone()));
    let first = {
        let d = d.clone();
        let (org, unit) = (w.org, w.unit);
        tokio::spawn(async move { d.dispatch(org, unit, id, attempt, None).await })
    };
    gate.entered.notified().await;
    // The correction commits while the first call is in flight, and replaces the attempt.
    let second_attempt = change_email(&w, id, Some("fixed@example.com"))
        .await
        .expect("a replacement attempt");
    assert_ne!(Some(second_attempt), attempt);
    gate.release.notify_one();
    assert_eq!(first.await.unwrap().unwrap(), Dispatched::Late);
    // The late acceptance wrote no status and no digest.
    let mid = state(&w, id).await;
    assert_eq!(mid.status, Some(NoticeStatus::Pending));
    assert!(mid.address.is_none());
    assert_eq!(
        mid.attempt.as_ref().map(|a| a.digest),
        Some(digest_of(&w, "fixed@example.com"))
    );
    // The replacement reaches the corrected address, and the binding names it.
    assert_eq!(
        d.dispatch(w.org, w.unit, id, Some(second_attempt), None)
            .await
            .unwrap(),
        Dispatched::Sent
    );
    assert_eq!(
        recipients(&gate.inner),
        ["typo@example.com", "fixed@example.com"]
    );
    assert_eq!(
        state(&w, id).await.address,
        Some(("email".to_owned(), digest_of(&w, "fixed@example.com")))
    );
}

#[tokio::test]
async fn staff_recording_or_erasure_prevents_an_in_flight_acceptance_from_binding() {
    let w = world().await;
    for (email, erase) in [("record@example.com", false), ("erase@example.com", true)] {
        let (id, attempt) = create(&w, Some(email), None).await;
        let gate = Arc::new(DelayFirstAcceptance::default());
        let dispatch = dispatcher(&w, gate.clone());
        let (org, unit) = (w.org, w.unit);
        let sending =
            tokio::spawn(async move { dispatch.dispatch(org, unit, id, attempt, None).await });
        tokio::time::timeout(Duration::from_secs(5), gate.entered.notified())
            .await
            .expect("the attempt is in flight");

        if erase {
            testing::anonymize_candidate(&w.pool, id, start()).await;
        } else {
            let mut tx = testing::tenant_tx(&w.pool, w.org).await;
            repo::candidates::get_for_update(&mut tx, unit, id)
                .await
                .unwrap()
                .unwrap();
            notice::record(
                &mut tx,
                unit,
                id,
                ReceivedVia::Letter,
                start(),
                &audit_context(),
                start(),
                &ats_core::queue::NoStageEntry,
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
        }

        gate.release.notify_one();
        assert_eq!(sending.await.unwrap().unwrap(), Dispatched::Late);
        let mut tx = testing::tenant_tx(&w.pool, w.org).await;
        let persisted = repo::privacy_notice::get(&mut tx, unit, id).await.unwrap();
        if erase {
            assert!(persisted.is_none());
        } else {
            let persisted = persisted.unwrap();
            assert_eq!(persisted.status, Some(NoticeStatus::Recorded));
            assert_eq!(persisted.outcome, Some(NoticeOutcome::Letter));
            assert!(persisted.address.is_none());
        }
    }
}

#[tokio::test]
async fn a_second_correction_fences_the_replacement_that_is_already_in_flight() {
    let w = world().await;
    let (id, initial) = create(&w, Some("initial@example.com"), None).await;
    let sender = Arc::new(RecordingEmailSender::new());
    let first = dispatcher(&w, sender);
    assert_eq!(
        first
            .dispatch(w.org, w.unit, id, initial, None)
            .await
            .unwrap(),
        Dispatched::Sent
    );
    let replacement = change_email(&w, id, Some("replacement@example.com")).await;
    let gate = Arc::new(DelayFirstAcceptance::default());
    let dispatch = dispatcher(&w, gate.clone());
    let (org, unit) = (w.org, w.unit);
    let sending =
        tokio::spawn(async move { dispatch.dispatch(org, unit, id, replacement, None).await });
    tokio::time::timeout(Duration::from_secs(5), gate.entered.notified())
        .await
        .expect("the replacement is in flight");

    let current = change_email(&w, id, Some("current@example.com")).await;
    gate.release.notify_one();
    assert_eq!(sending.await.unwrap().unwrap(), Dispatched::Late);
    let pending = state(&w, id).await;
    assert_eq!(pending.status, Some(NoticeStatus::Pending));
    assert!(pending.address.is_none());
    assert_eq!(pending.attempt.as_ref().map(|attempt| attempt.id), current);

    let dispatch = dispatcher(&w, gate);
    assert_eq!(
        dispatch
            .dispatch(org, unit, id, current, None)
            .await
            .unwrap(),
        Dispatched::Sent
    );
    assert_eq!(
        state(&w, id).await.address,
        Some(("email".to_owned(), digest_of(&w, "current@example.com")))
    );
}

#[tokio::test]
async fn a_correction_or_an_erasure_before_the_final_check_makes_no_provider_call() {
    let w = world().await;
    let sender = Arc::new(RecordingEmailSender::new());
    let d = dispatcher(&w, sender.clone());

    // A correction committed before the task runs: the attempt it was queued with is gone.
    let (corrected, stale) = create(&w, Some("typo@example.com"), None).await;
    let current = change_email(&w, corrected, Some("fixed@example.com")).await;
    assert_eq!(
        d.dispatch(w.org, w.unit, corrected, stale, None)
            .await
            .unwrap(),
        Dispatched::Skipped
    );
    assert!(
        sender.sent().is_empty(),
        "a stale attempt makes no provider request"
    );
    // The current attempt still goes out, to the corrected address only.
    assert_eq!(
        d.dispatch(w.org, w.unit, corrected, current, None)
            .await
            .unwrap(),
        Dispatched::Sent
    );
    assert_eq!(recipients(&sender), ["fixed@example.com"]);

    // An erasure committed before the task runs.
    let (erased, attempt) = create(&w, Some("erased@example.com"), None).await;
    testing::anonymize_candidate(&w.pool, erased, start()).await;
    assert_eq!(
        d.dispatch(w.org, w.unit, erased, attempt, None)
            .await
            .unwrap(),
        Dispatched::Skipped
    );
    assert_eq!(sender.sent().len(), 1, "no request for an erased candidate");
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    assert!(
        repo::privacy_notice::get(&mut tx, w.unit, erased)
            .await
            .unwrap()
            .is_none(),
        "an erased candidate has no notice columns"
    );
}

#[tokio::test]
async fn a_candidate_without_an_email_is_undelivered_and_an_email_added_later_sends_it_once() {
    let w = world().await;
    let (id, attempt) = create(&w, None, Some("+14155550123")).await;
    assert!(attempt.is_none());
    let undelivered = state(&w, id).await;
    assert_eq!(undelivered.status, Some(NoticeStatus::Undelivered));
    assert_eq!(undelivered.outcome, Some(NoticeOutcome::ChannelUnavailable));
    let (bare, _) = create(&w, None, None).await;
    // The same candidate has a linkedin key only: no phone, so no address at all.
    assert_eq!(
        state(&w, bare).await.outcome,
        Some(NoticeOutcome::NoAddress)
    );
    // Overdue from the original deadline for a notice that is still owed.
    let thirty_one_days = start() + Duration::from_secs(31 * 86400);
    assert!(undelivered.is_overdue(thirty_one_days));

    let sender = Arc::new(RecordingEmailSender::new());
    let d = dispatcher(&w, sender.clone());
    let added = change_email(&w, id, Some("ana@example.com")).await;
    assert!(added.is_some());
    assert_eq!(
        d.dispatch(w.org, w.unit, id, added, None).await.unwrap(),
        Dispatched::Sent
    );
    // Sent once: nothing sends it again.
    assert_eq!(
        notice::sweep(&d, w.org).await.unwrap(),
        notice::SweepReport::default()
    );
    assert_eq!(sender.sent().len(), 1);
}

#[tokio::test]
async fn clearing_the_email_of_a_pending_first_attempt_with_a_phone_on_record_settles_in_the_same_transaction()
 {
    let w = world().await;
    let (id, _) = create(&w, Some("ana@example.com"), Some("+14155550123")).await;
    assert_eq!(state(&w, id).await.status, Some(NoticeStatus::Pending));
    let none = change_email(&w, id, None).await;
    assert!(none.is_none(), "nothing to send");
    let settled = state(&w, id).await;
    assert_eq!(settled.status, Some(NoticeStatus::Undelivered));
    assert_eq!(settled.outcome, Some(NoticeOutcome::ChannelUnavailable));
    assert!(settled.attempt.is_none());
    let trail = testing::snapshot(&w.pool, "audit_logs").await.join("\n");
    assert!(trail.contains("privacy_notice.undelivered"), "{trail}");
}

#[tokio::test]
async fn a_notice_sent_on_day_one_and_corrected_on_day_forty_reads_overdue_until_the_replacement_is_accepted()
 {
    let w = world().await;
    let (id, attempt) = create(&w, Some("old@example.com"), None).await;
    let sender = Arc::new(RecordingEmailSender::new());
    let d = dispatcher(&w, sender.clone());
    assert_eq!(
        d.dispatch(w.org, w.unit, id, attempt, None).await.unwrap(),
        Dispatched::Sent
    );
    let original_deadline = state(&w, id).await.due_at;
    w.clock.advance(Duration::from_secs(40 * 86400));
    let replacement = change_email(&w, id, Some("new@example.com")).await;
    let reopened = state(&w, id).await;
    assert_eq!(reopened.status, Some(NoticeStatus::Pending));
    assert_eq!(reopened.due_at, original_deadline, "the original deadline");
    assert!(reopened.address.is_none() && reopened.reopened_at.is_some());
    let now = ats_core::ai::Clock::now(w.clock.as_ref());
    assert!(reopened.is_overdue(now), "overdue at once");
    // A failing sender keeps it pending, and overdue.
    sender.fail_next(EmailError::Rejected {
        permanent: false,
        cause: ats_core::email::RejectionCause::Other,
    });
    assert_eq!(
        d.dispatch(w.org, w.unit, id, replacement, None)
            .await
            .unwrap(),
        Dispatched::Retry
    );
    assert!(state(&w, id).await.is_overdue(now));
    // The replacement is accepted: no longer owed.
    assert_eq!(
        d.dispatch(w.org, w.unit, id, replacement, None)
            .await
            .unwrap(),
        Dispatched::Sent
    );
    let done = state(&w, id).await;
    assert!(!done.is_overdue(now));
    assert_eq!(done.reopened_at, None);
    assert_eq!(recipients(&sender), ["old@example.com", "new@example.com"]);
    let trail = testing::snapshot(&w.pool, "audit_logs").await.join("\n");
    assert!(trail.contains("privacy_notice.reopened"), "{trail}");
}

#[tokio::test]
async fn a_rate_limited_notice_retries_the_same_attempt_on_the_next_sweep() {
    let w = world().await;
    let (id, attempt) = create(&w, Some("ana@example.com"), None).await;
    let original = state(&w, id).await;

    let limiting =
        email_support::MockResend::start(email_support::Fixture::load("rate_limited")).await;
    let mut d = dispatcher(&w, Arc::new(email_support::sender(&limiting)));
    assert_eq!(
        d.dispatch(w.org, w.unit, id, attempt, None).await.unwrap(),
        Dispatched::Retry
    );
    assert_eq!(state(&w, id).await, original);

    let recovered = email_support::MockResend::start(email_support::Fixture::load("success")).await;
    d.sender = Arc::new(email_support::sender(&recovered));
    assert_eq!(notice::sweep(&d, w.org).await.unwrap().sent, 1);
    let first = limiting.requests();
    let second = recovered.requests();
    assert_eq!(first.len(), 1);
    assert_eq!(second.len(), 1);
    assert_eq!(
        first[0].header("idempotency-key"),
        second[0].header("idempotency-key")
    );
    let delivered = state(&w, id).await;
    assert_eq!(delivered.status, Some(NoticeStatus::Sent));
    assert_eq!(delivered.due_at, original.due_at);
}

/// A legacy send stays owed until the sweep gives it to the corrected address through the
/// configured recovery origin, preserving the original deadline.
#[tokio::test]
async fn the_upgrade_sweep_redelivers_to_the_corrected_address_with_the_pinned_origin() {
    use sqlx::migrate::Migrator;
    use std::borrow::Cow;

    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.unwrap();
    let previous = Migrator {
        migrations: Cow::Owned(
            db::MIGRATOR
                .iter()
                .filter(|migration| migration.version < 20261225000000)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    };
    previous.run(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "legacy").await;
    let user = testing::insert_user(
        &pool,
        org,
        "owner@legacy.test",
        ats_core::auth::OrgRole::Owner,
        None,
    )
    .await;
    // Created and emailed before the upgrade, then corrected: the notice went to the old address.
    let id = testing::insert_candidate(
        &pool,
        org,
        unit,
        user,
        "Old Ana",
        "old@example.com",
        start() + Duration::from_secs(86400),
    )
    .await;
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL talvoro.system_access = 'on'")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE candidates SET email = 'corrected@example.com' WHERE id = $1")
        .bind(id.as_uuid())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    db::migrate(&pool).await.unwrap();

    let w = World {
        _db: db,
        pool: pool.clone(),
        org,
        unit,
        user,
        clock: Arc::new(ManualClock::new(start())),
        keys: testing::digest_keys(),
    };
    let migrated = state(&w, id).await;
    assert_eq!(
        migrated.status,
        Some(NoticeStatus::Pending),
        "never `sent` without an address"
    );
    assert!(migrated.address.is_none() && migrated.attempt.is_none());
    assert_eq!(
        migrated.due_at,
        Some(start() + Duration::from_secs(31 * 86400)),
        "the original deadline"
    );
    assert!(migrated.legacy_redelivery);
    let sender = Arc::new(RecordingEmailSender::new());
    let mut first = dispatcher(&w, sender.clone());
    for recovery_origin in [None, Some("invalid"), Some(RECOVERY_ORIGIN)] {
        first.recovery_origin = recovery_origin.map(str::to_owned);
        assert_eq!(
            notice::sweep(&first, org).await.unwrap(),
            notice::SweepReport::default()
        );
        assert!(sender.sent().is_empty());
        assert_eq!(state(&w, id).await, migrated);
    }

    struct SelectiveSender(Arc<RecordingEmailSender>);

    impl EmailSender for SelectiveSender {
        fn send(&self, email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
            if email.to()[0].address().starts_with("reject-") {
                return Box::pin(async {
                    Err(EmailError::Rejected {
                        permanent: true,
                        cause: ats_core::email::RejectionCause::Other,
                    })
                });
            }
            self.0.send(email)
        }
    }

    // Fill the first page with older notices that the provider definitively rejects.
    for index in 0..100 {
        create(&w, Some(&format!("reject-{index}@example.com")), None).await;
    }
    first.sender = Arc::new(SelectiveSender(sender.clone()));
    first.trusted_origins.push(RECOVERY_ORIGIN.to_owned());
    sender.fail_next(EmailError::Rejected {
        permanent: false,
        cause: ats_core::email::RejectionCause::Other,
    });
    let report = notice::sweep(&first, org).await.unwrap();
    assert_eq!(report.retry, 101, "{report:?}");
    let pending = state(&w, id).await;
    assert!(!pending.legacy_redelivery);
    assert!(pending.address.is_none());
    let attempt = pending.attempt.unwrap();
    assert_eq!(attempt.digest, digest_of(&w, "corrected@example.com"));
    assert_eq!(attempt.origin.as_deref(), Some(RECOVERY_ORIGIN));

    let mut peer = first.clone();
    peer.public_origin = PEER_ORIGIN.to_owned();
    let report = notice::sweep(&peer, org).await.unwrap();
    assert_eq!(report.sent, 1, "{report:?}");
    assert_eq!(recipients(&sender), ["corrected@example.com"]);
    let messages = sender.sent();
    assert!(
        messages[0]
            .email
            .text_body()
            .contains(&format!("{RECOVERY_ORIGIN}/privacy/legacy/open#token="))
    );
    assert_eq!(
        notice::sweep(&first, org).await.unwrap(),
        notice::SweepReport {
            retry: 100,
            ..notice::SweepReport::default()
        }
    );
    assert_eq!(sender.sent().len(), 1, "once");
    let delivered = state(&w, id).await;
    assert_eq!(delivered.due_at, migrated.due_at);
    assert_eq!(
        delivered.address,
        Some(("email".to_owned(), digest_of(&w, "corrected@example.com")))
    );
}
