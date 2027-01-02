//! ATS-002 S3 AC 2, 3, 4, and 6: privacy portal sign-in by magic link (consent and privacy spec
//! §7.3, decisions B1 and P9; ADR 0004 §6).
//!
//! - AC 2: the link arrives in Mailpit (found by the Message-ID Veytor stored on the link) with
//!   its token in the fragment; it opens one session, once, for 24 hours; sessions end after 30
//!   minutes idle or 2 hours, on the injectable clock; every unsafe portal request needs the
//!   public `Origin`; two concurrent redemptions of one token open exactly one session.
//! - AC 3 (B1): every link request answers the same, whatever the account, before any lookup or
//!   email; no log line names the email; the address counter counts submitted values.
//! - AC 4: creating a candidate emails the privacy notice with a working link.
//! - AC 6: a portal session never opens a staff route, a staff session never opens a portal
//!   route, and a portal request with a Bearer key is refused, over every documented operation.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use ats_api::openapi;
use ats_core::candidates::effective_profile;
use ats_core::country_packs::{CountryCode, NoticeKind, NoticeLocale};
use ats_core::email::{
    BoxFuture, EmailError, EmailSender, OutboundEmail, RecordingEmailSender, SentEmail,
};
use ats_core::ids::PortalLinkId;
use ats_core::portal::emails::{self, PortalEmail, PortalEmailKind};
use ats_core::portal::throttle::address_counter_key;
use ats_core::testing;
use axum::body::Body;
use axum::http::Request;
use common::portal::{
    create_candidate, open_path, portal_call, portal_request, redeem, request_link,
};
use common::team::{MAIL_WAIT, MailpitSender, Org, link_token, org};
use common::{AuthApp, CapturedLogs, TestResponse, call};
use serde_json::{Value, json};
use tokio::sync::{Notify, Semaphore};

/// A distinct client address per request, so the per-IP limit never answers instead.
fn next_peer() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let n = NEXT.fetch_add(1, Ordering::SeqCst);
    format!("203.0.{}.{}", (n >> 8) & 255, n & 255)
}

fn unique_email(prefix: &str) -> String {
    format!("{prefix}-{}@example.com", uuid::Uuid::new_v4().simple())
}

/// A candidate of `unit`, created through the staff API.
async fn candidate(
    app: &AuthApp,
    org: &Org,
    unit: ats_core::ids::BusinessUnitId,
    email: &str,
) -> String {
    let response = create_candidate(
        app,
        &org.owner_token,
        unit,
        json!({ "full_name": "Ana Souza", "email": email }),
    )
    .await;
    assert_eq!(response.status, 201, "{}", response.text);
    response.json()["id"].as_str().unwrap().to_owned()
}

/// The link token of the last message a recording sender stored.
fn last_token(sender: &RecordingEmailSender, slug: &str) -> String {
    common::team::recorded_token(sender, &open_path(slug))
}

/// Corrections also send key-change notices, so select the recipient's latest actual link.
fn last_token_to(sender: &RecordingEmailSender, slug: &str, recipient: &str) -> String {
    let path = open_path(slug);
    let prefix = format!("{}{path}#token=", common::ORIGIN);
    let sent = sender.sent();
    let latest = sent
        .iter()
        .rev()
        .find(|message| {
            message
                .email
                .to()
                .iter()
                .any(|mailbox| mailbox.address() == recipient)
                && message.email.text_body().contains(&prefix)
        })
        .expect("a portal link was sent to this recipient");
    link_token(latest.email.text_body(), &path)
}

#[tokio::test]
async fn a_link_arrives_by_its_message_id_and_opens_one_session_once() {
    let sender = MailpitSender::new();
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let email = unique_email("ana");
    let id = candidate(&app, &acme, acme.unit, &email).await;

    let response = request_link(&app, " ACME ", &email.to_uppercase(), &next_peer()).await;
    assert_eq!(response.status, 202, "{}", response.text);
    assert_eq!(response.text, "");
    let (message_id, to) = sender.sent().pop().expect("the link email");
    assert_eq!(to, email);
    let message = sender
        .mailpit
        .find_by_message_id(&message_id, MAIL_WAIT)
        .await;
    assert_eq!(message.subject, "Your privacy portal link for acme Inc.");
    assert_eq!(message.message_id, message_id);
    // The Message-ID is the one Veytor generated and stored on the link (the evidence).
    let links = testing::snapshot(&app.pool, "portal_links").await;
    assert!(
        links.iter().any(|row| row.contains(&message_id)),
        "{links:?}"
    );
    assert!(message_id.ends_with("@ats.veytor.test"), "{message_id}");
    let token = link_token(&message.text, &open_path("acme"));

    let request = portal_request(
        "POST",
        "/v1/portal/sessions",
        None,
        Some(&json!({ "token": token })),
        common::PEER,
    );
    let opened = common::send(&app.router, common::with_old_cookie(request, "portal")).await;
    assert_eq!(opened.status, 200, "{}", opened.text);
    opened.assert_sets_and_clears_old("portal");
    let cookie = opened.portal_cookie();
    assert_eq!(
        opened.set_cookie(),
        format!("__Host-veytor_portal={cookie}; HttpOnly; Secure; SameSite=Lax; Path=/")
    );
    let me = opened.json();
    assert_eq!(me["candidate"]["email"], email);
    assert_eq!(me["candidate"]["full_name"], "Ana Souza");
    assert_eq!(me["controller"]["organization_name"], "acme Inc.");
    assert_eq!(me["controller"]["country_code"], "BR");
    assert_eq!(me["profile"]["response_days"]["export"], 15);
    for purpose in ["ai_scoring", "interview_recording", "talent_pool"] {
        assert_eq!(me["consents"][purpose]["status"], "none", "{purpose}");
        let expected = if purpose == "interview_recording" {
            2
        } else {
            1
        };
        assert_eq!(me["notices"][purpose]["version"], expected, "{purpose}");
    }
    assert!(
        me["notices"]["privacy"]["text"]
            .as_str()
            .unwrap()
            .contains("acme Inc.")
    );
    assert_eq!(me["ai_evaluations"], json!([]));
    assert_eq!(me["requests"], json!([]));
    let read = portal_call(&app.router, "GET", "/v1/portal/me", &cookie, None).await;
    assert_eq!(read.status, 200, "{}", read.text);
    assert_eq!(read.json()["candidate"]["email"], email);
    let reference = me["session_reference"].as_str().expect("session reference");
    assert!(!reference.is_empty());
    assert_ne!(reference, cookie);
    assert_eq!(read.json()["session_reference"], reference);

    // Single use.
    let again = redeem(&app.router, &token).await;
    common::team::assert_problem(&again, 400, "invalid-token");

    // `portal.signed_in` names the candidate and the session only.
    let trail = testing::snapshot(&app.pool, "audit_logs").await;
    let signed_in: Vec<_> = trail
        .iter()
        .filter(|row| row.contains("portal.signed_in"))
        .collect();
    assert_eq!(signed_in.len(), 1, "{trail:?}");
    assert!(signed_in[0].contains(&id));

    // Sign-out ends the session and clears the cookie.
    let out = common::send(
        &app.router,
        portal_request(
            "DELETE",
            "/v1/portal/sessions/current",
            Some(&cookie),
            None,
            common::PEER,
        ),
    )
    .await;
    assert_eq!(out.status, 204, "{}", out.text);
    let cleared: Vec<&str> = out
        .headers
        .get_all("set-cookie")
        .iter()
        .map(|value| value.to_str().unwrap())
        .collect();
    assert_eq!(cleared.len(), 4, "{cleared:?}");
    assert!(cleared.iter().all(|value| value.contains("Max-Age=0")));
    let gone = portal_call(&app.router, "GET", "/v1/portal/me", &cookie, None).await;
    common::team::assert_problem(&gone, 401, "unauthenticated");
}

/// The subject of the privacy notice email for `organization_name` in `locale`, from the email
/// template itself, so the test holds no candidate-facing text.
fn notice_email_subject(organization_name: &str, locale: NoticeLocale) -> String {
    emails::build(&PortalEmail {
        kind: PortalEmailKind::PrivacyNotice,
        link_id: PortalLinkId::new(),
        to: "candidate@example.com",
        locale,
        organization_name,
        business_unit_name: "unit",
        link: "https://ats.example.com/privacy/acme/open#token=x",
        expires_at: jiff::Timestamp::UNIX_EPOCH,
        notice: Some("notice"),
        message_id: "notice@ats.example.com",
    })
    .expect("a valid privacy notice email")
    .subject()
    .to_owned()
}

/// The first heading of the `br` pack's privacy notice in `locale`.
fn br_privacy_notice_heading(locale: NoticeLocale) -> String {
    let unit = CountryCode::parse("BR").expect("BR is a country code");
    effective_profile(unit, None)
        .notices
        .get(NoticeKind::Privacy, locale)
        .template()
        .lines()
        .find(|line| line.starts_with("# "))
        .expect("the privacy notice has a heading")
        .to_owned()
}

#[tokio::test]
async fn creating_a_candidate_emails_the_privacy_notice_with_a_working_link() {
    let sender = MailpitSender::new();
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let email = unique_email("notice");
    let response = create_candidate(
        &app,
        &acme.owner_token,
        acme.unit,
        json!({ "full_name": "Ana Souza", "email": email, "locale": "pt-BR" }),
    )
    .await;
    assert_eq!(response.status, 201, "{}", response.text);
    let id = response.json()["id"].as_str().unwrap().to_owned();

    let (message_id, to) = sender.sent().pop().expect("the privacy notice");
    assert_eq!(to, email);
    let message = sender
        .mailpit
        .find_by_message_id(&message_id, MAIL_WAIT)
        .await;
    // The subject and the notice are the candidate's locale, `pt-BR`, never the default.
    assert_eq!(
        message.subject,
        notice_email_subject("acme Inc.", NoticeLocale::PtBr)
    );
    assert_ne!(
        message.subject,
        notice_email_subject("acme Inc.", NoticeLocale::EnUs)
    );
    // The `br` pack's privacy notice in the candidate's locale, filled for this controller.
    let heading = br_privacy_notice_heading(NoticeLocale::PtBr);
    assert_ne!(heading, br_privacy_notice_heading(NoticeLocale::EnUs));
    assert!(message.text.contains(&heading), "{}", message.text);
    let token = link_token(&message.text, &open_path("acme"));
    let opened = redeem(&app.router, &token).await;
    assert_eq!(opened.status, 200, "{}", opened.text);
    assert_eq!(opened.json()["candidate"]["locale"], "pt-BR");

    let trail = testing::snapshot(&app.pool, "audit_logs").await;
    let sent: Vec<_> = trail
        .iter()
        .filter(|row| row.contains("portal.link_sent") && row.contains("privacy_notice"))
        .collect();
    assert_eq!(sent.len(), 1, "{trail:?}");
    assert!(sent[0].contains(&id));
}

#[tokio::test]
async fn malformed_and_unknown_portal_links_return_invalid_token() {
    let app = AuthApp::new().await;
    let unknown = ats_core::auth::link_token::LinkToken::generate();
    for token in ["malformed", unknown.expose()] {
        let refused = redeem(&app.router, token).await;
        common::team::assert_problem(&refused, 400, "invalid-token");
    }
}

#[tokio::test]
async fn links_last_24_hours_and_sessions_follow_the_clock() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let email = unique_email("clock");
    candidate(&app, &acme, acme.unit, &email).await;

    // A link 24 hours old no longer works.
    request_link(&app, "acme", &email, &next_peer()).await;
    let expired = last_token(&sender, "acme");
    app.clock.advance(Duration::from_secs(24 * 3600));
    common::team::assert_problem(&redeem(&app.router, &expired).await, 400, "invalid-token");

    // 30 minutes without use end a session; use extends it.
    request_link(&app, "acme", &email, &next_peer()).await;
    let cookie = redeem(&app.router, &last_token(&sender, "acme"))
        .await
        .portal_cookie();
    let me = |cookie: String| {
        let router = app.router.clone();
        async move {
            portal_call(&router, "GET", "/v1/portal/me", &cookie, None)
                .await
                .status
        }
    };
    app.clock.advance(Duration::from_secs(29 * 60));
    assert_eq!(me(cookie.clone()).await, 200);
    app.clock.advance(Duration::from_secs(29 * 60));
    assert_eq!(me(cookie.clone()).await, 200);
    app.clock.advance(Duration::from_secs(30 * 60));
    assert_eq!(me(cookie.clone()).await, 401);

    // 2 hours end a session however active.
    request_link(&app, "acme", &email, &next_peer()).await;
    let cookie = redeem(&app.router, &last_token(&sender, "acme"))
        .await
        .portal_cookie();
    for _ in 0..4 {
        app.clock.advance(Duration::from_secs(29 * 60));
        assert_eq!(me(cookie.clone()).await, 200);
    }
    app.clock.advance(Duration::from_secs(5 * 60));
    assert_eq!(me(cookie.clone()).await, 401);
}

#[tokio::test]
async fn the_handler_transaction_rechecks_expiry_after_authentication() {
    use ats_api::auth::portal::optional_portal_session;
    use ats_api::error::ApiError;
    use ats_core::portal::{PortalAccess, SESSION_IDLE_TIMEOUT};

    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    candidate(&app, &acme, acme.unit, &unique_email("expiry")).await;
    let opened = redeem(&app.router, &last_token(&sender, "acme")).await;
    let request = portal_request(
        "GET",
        "/v1/portal/me",
        Some(&opened.portal_cookie()),
        None,
        common::PEER,
    );
    let state = common::state(app.pool.clone()).with_clock(app.clock.clone());
    let ctx = optional_portal_session(request.headers(), &state)
        .await
        .unwrap()
        .expect("the freshly opened session authenticates");

    app.clock
        .advance(SESSION_IDLE_TIMEOUT - Duration::from_secs(1));
    ctx.tenant_tx(PortalAccess::Read)
        .await
        .unwrap()
        .commit()
        .await
        .unwrap();
    app.clock.advance(Duration::from_secs(1));
    assert!(matches!(
        ctx.tenant_tx(PortalAccess::Read).await,
        Err(ApiError::Unauthenticated)
    ));
}

#[test]
fn correcting_the_email_revokes_both_credentials_even_if_the_address_returns() {
    use proptest::prelude::*;
    use proptest::test_runner::{Config, TestRunner};

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (sender, app, acme) = runtime.block_on(async {
        let sender = Arc::new(RecordingEmailSender::new());
        let app = AuthApp::with_email(sender.clone()).await;
        let acme = org(&app, "acme").await;
        (sender, app, acme)
    });
    let mut runner = TestRunner::new(Config {
        cases: 8,
        failure_persistence: None,
        ..Default::default()
    });
    runner
        .run(
            &proptest::collection::vec(any::<u16>(), 1..=3),
            |suffixes| {
                runtime.block_on(assert_email_corrections(&app, &acme, &sender, &suffixes));
                Ok(())
            },
        )
        .unwrap();
}

async fn assert_email_corrections(
    app: &AuthApp,
    acme: &Org,
    sender: &RecordingEmailSender,
    suffixes: &[u16],
) {
    let original = unique_email("original");
    let id = candidate(app, acme, acme.unit, &original).await;
    let notice = last_token_to(sender, "acme", &original);
    let opened = redeem(&app.router, &notice).await;
    assert_eq!(opened.status, 200, "{}", opened.text);
    let cookie = opened.portal_cookie();
    assert_eq!(
        request_link(app, "acme", &original, &next_peer())
            .await
            .status,
        202
    );
    let unused = last_token_to(sender, "acme", &original);
    assert_ne!(unused, notice, "the unused link is newly issued");

    let path = format!("/v1/business-units/{}/candidates/{id}", acme.unit);
    let unchanged = common::call(
        &app.router,
        "PATCH",
        &path,
        &acme.owner_token,
        Some(json!({ "email": original.to_uppercase(), "full_name": "Ana Example" })),
    )
    .await;
    assert_eq!(unchanged.status, 200, "{}", unchanged.text);
    let me = portal_call(&app.router, "GET", "/v1/portal/me", &cookie, None).await;
    assert_eq!(me.status, 200, "{}", me.text);

    let corrected = suffixes
        .iter()
        .enumerate()
        .map(|(i, suffix)| unique_email(&format!("corrected-{i}-{suffix}")));
    for email in corrected.chain([original]) {
        let changed = common::call(
            &app.router,
            "PATCH",
            &path,
            &acme.owner_token,
            Some(json!({ "email": email })),
        )
        .await;
        assert_eq!(changed.status, 200, "{}", changed.text);
        let me = portal_call(&app.router, "GET", "/v1/portal/me", &cookie, None).await;
        common::team::assert_problem(&me, 401, "unauthenticated");
        let refused = redeem(&app.router, &unused).await;
        common::team::assert_problem(&refused, 400, "invalid-token");

        assert_eq!(
            request_link(app, "acme", &email, &next_peer()).await.status,
            202
        );
        let fresh = redeem(&app.router, &last_token_to(sender, "acme", &email)).await;
        assert_eq!(fresh.status, 200, "{}", fresh.text);
        assert_eq!(fresh.json()["candidate"]["email"], email.as_str());
    }
}

#[tokio::test]
async fn spent_and_expired_links_do_not_wait_for_the_candidate_lock() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let email = unique_email("invalid-link");
    let id = candidate(&app, &acme, acme.unit, &email).await;

    assert_eq!(
        request_link(&app, "acme", &email, &next_peer())
            .await
            .status,
        202
    );
    let expired = last_token(&sender, "acme");
    app.clock.advance(Duration::from_secs(24 * 3600));
    assert_eq!(
        request_link(&app, "acme", &email, &next_peer())
            .await
            .status,
        202
    );
    let spent = last_token(&sender, "acme");
    assert_eq!(redeem(&app.router, &spent).await.status, 200);

    let mut holder = testing::tenant_tx(&app.pool, acme.id).await;
    testing::try_execute(
        &mut holder,
        "SELECT 1 FROM candidates WHERE organization_id = $1 AND id = $2 FOR UPDATE",
        acme.id.as_uuid(),
        uuid::Uuid::parse_str(&id).unwrap(),
    )
    .await
    .expect("lock the candidate");
    let pid = testing::backend_pid(&mut holder).await;

    for (kind, token) in [("spent", spent), ("expired", expired)] {
        let response = tokio::select! {
            response = redeem(&app.router, &token) => response,
            () = testing::until_someone_waits_on(&app.pool, pid) => {
                panic!("{kind} link waits for the candidate lock");
            }
        };
        common::team::assert_problem(&response, 400, "invalid-token");
    }
    holder.commit().await.unwrap();
}

#[tokio::test]
async fn an_expired_session_is_refused_during_a_candidate_write() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let id = candidate(&app, &acme, acme.unit, &unique_email("expired-session")).await;
    let opened = redeem(&app.router, &last_token(&sender, "acme")).await;
    assert_eq!(opened.status, 200, "{}", opened.text);
    let cookie = opened.portal_cookie();
    app.clock.advance(ats_core::portal::SESSION_IDLE_TIMEOUT);

    let mut writer = testing::tenant_tx(&app.pool, acme.id).await;
    testing::try_execute(
        &mut writer,
        "UPDATE candidates SET full_name = 'Updated Name' WHERE organization_id = $1 AND id = $2",
        acme.id.as_uuid(),
        uuid::Uuid::parse_str(&id).unwrap(),
    )
    .await
    .expect("update the candidate");
    let pid = testing::backend_pid(&mut writer).await;

    let response = tokio::select! {
        response = portal_call(&app.router, "GET", "/v1/portal/me", &cookie, None) => response,
        () = testing::until_someone_waits_on(&app.pool, pid) => {
            panic!("expired session waits for the candidate write");
        }
    };
    common::team::assert_problem(&response, 401, "unauthenticated");
    writer.commit().await.unwrap();
}

#[tokio::test]
async fn portal_session_authentication_times_out_and_can_be_retried() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let id = candidate(&app, &acme, acme.unit, &unique_email("contended-session")).await;
    let opened = redeem(&app.router, &last_token(&sender, "acme")).await;
    assert_eq!(opened.status, 200, "{}", opened.text);
    let cookie = opened.portal_cookie();
    let mut writer = testing::tenant_tx(&app.pool, acme.id).await;
    testing::try_execute(
        &mut writer,
        "UPDATE candidates SET full_name = 'Updated Name' WHERE organization_id = $1 AND id = $2",
        acme.id.as_uuid(),
        uuid::Uuid::parse_str(&id).unwrap(),
    )
    .await
    .expect("update the candidate");

    let response = tokio::time::timeout(
        Duration::from_secs(5),
        portal_call(&app.router, "GET", "/v1/portal/me", &cookie, None),
    )
    .await
    .expect("authentication returns while the writer still holds the lock");
    common::team::assert_problem(&response, 503, "service-unavailable");
    writer.commit().await.unwrap();

    let retry = portal_call(&app.router, "GET", "/v1/portal/me", &cookie, None).await;
    assert_eq!(retry.status, 200, "{}", retry.text);
    assert_eq!(retry.json()["candidate"]["full_name"], "Updated Name");
}

#[tokio::test]
async fn portal_session_authentication_leaves_pool_capacity_for_unrelated_requests() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let id = candidate(&app, &acme, acme.unit, &unique_email("portal-capacity")).await;
    let opened = redeem(&app.router, &last_token(&sender, "acme")).await;
    assert_eq!(opened.status, 200, "{}", opened.text);
    let cookie = opened.portal_cookie();

    // The writer and lock observation use separate connections from the two-slot API pool.
    let mut settings = app.test_db.settings();
    settings.max_connections = 2;
    let pool = ats_core::db::connect(&settings).await.unwrap();
    let router = ats_api::app::router(
        common::state(pool)
            .with_clock(app.clock.clone())
            .with_portal_wait(Duration::from_millis(50)),
        ats_api::app::LayerConfig::default(),
    );
    let mut writer = testing::tenant_tx(&app.pool, acme.id).await;
    testing::try_execute(
        &mut writer,
        "UPDATE candidates SET full_name = 'Updated Name' WHERE organization_id = $1 AND id = $2",
        acme.id.as_uuid(),
        uuid::Uuid::parse_str(&id).unwrap(),
    )
    .await
    .expect("update the candidate");
    let pid = testing::backend_pid(&mut writer).await;

    let first = portal_call(&router, "GET", "/v1/portal/me", &cookie, None);
    tokio::pin!(first);
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::select! {
            response = &mut first => panic!("first request completed early: {}", response.text),
            () = testing::until_someone_waits_on(&app.pool, pid) => {}
        }
        tokio::select! {
            response = &mut first => panic!("pool capacity was not demonstrated before timeout: {}", response.text),
            () = async {
                let excess = portal_call(&router, "GET", "/v1/portal/me", &cookie, None).await;
                common::team::assert_problem(&excess, 503, "service-unavailable");
                let ready = common::get(&router, "/readyz").await;
                assert_eq!(ready.status, 200, "{}", ready.text);
            } => {}
        }
    })
    .await
    .expect("excess portal work cannot take the connection reserved for other requests");
    writer.commit().await.unwrap();
    let response = first.await;
    assert_eq!(response.status, 200, "{}", response.text);
}

/// Holds a shared lock on the candidate, as a concurrent reader does: authentication shares it
/// and passes, and only a portal write's exclusive lock has to wait for it.
async fn share_candidate(app: &AuthApp, acme: &Org, id: &str) -> ats_core::tenancy::TenantTx {
    let mut holder = testing::tenant_tx(&app.pool, acme.id).await;
    let locked = testing::try_execute(
        &mut holder,
        "SELECT 1 FROM candidates WHERE organization_id = $1 AND id = $2 FOR SHARE",
        acme.id.as_uuid(),
        uuid::Uuid::parse_str(id).unwrap(),
    )
    .await
    .expect("share the candidate");
    assert_eq!(locked, 1);
    holder
}

async fn portal_requests_of(app: &AuthApp, id: &str) -> usize {
    testing::snapshot(&app.pool, "privacy_requests")
        .await
        .iter()
        .filter(|row| row.contains(id))
        .count()
}

#[tokio::test]
async fn a_portal_write_times_out_on_the_candidate_lock_and_can_be_retried() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let id = candidate(&app, &acme, acme.unit, &unique_email("contended-write")).await;
    let opened = redeem(&app.router, &last_token(&sender, "acme")).await;
    assert_eq!(opened.status, 200, "{}", opened.text);
    let cookie = opened.portal_cookie();
    let body = json!({ "kind": "dispute", "message": "Please check my record." });

    let holder = share_candidate(&app, &acme, &id).await;
    let response = tokio::time::timeout(
        Duration::from_secs(5),
        portal_call(
            &app.router,
            "POST",
            "/v1/portal/requests",
            &cookie,
            Some(body.clone()),
        ),
    )
    .await
    .expect("the handler returns while the candidate is still locked");
    common::team::assert_problem(&response, 503, "service-unavailable");
    holder.commit().await.unwrap();
    assert_eq!(
        portal_requests_of(&app, &id).await,
        0,
        "the timeout rolled back"
    );

    let retry = portal_call(
        &app.router,
        "POST",
        "/v1/portal/requests",
        &cookie,
        Some(body),
    )
    .await;
    assert_eq!(retry.status, 201, "{}", retry.text);
    assert_eq!(portal_requests_of(&app, &id).await, 1);
}

#[tokio::test]
async fn a_portal_write_on_a_single_connection_pool_times_out_and_frees_the_connection() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let id = candidate(&app, &acme, acme.unit, &unique_email("single-connection")).await;
    let opened = redeem(&app.router, &last_token(&sender, "acme")).await;
    assert_eq!(opened.status, 200, "{}", opened.text);
    let cookie = opened.portal_cookie();
    let body = json!({ "kind": "dispute", "message": "Please check my record." });

    let mut settings = app.test_db.settings();
    settings.max_connections = 1;
    let pool = ats_core::db::connect(&settings).await.unwrap();
    let router = common::auth_router(&pool, app.clock.clone(), app.passwords.clone(), Vec::new());
    let holder = share_candidate(&app, &acme, &id).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        let response = portal_call(
            &router,
            "POST",
            "/v1/portal/requests",
            &cookie,
            Some(body.clone()),
        )
        .await;
        common::team::assert_problem(&response, 503, "service-unavailable");
        // The only connection went back to the pool while the candidate is still locked.
        let ready = common::get(&router, "/readyz").await;
        assert_eq!(ready.status, 200, "{}", ready.text);
    })
    .await
    .expect("the handler returns while the candidate is still locked");
    holder.commit().await.unwrap();
    assert_eq!(
        portal_requests_of(&app, &id).await,
        0,
        "the timeout rolled back"
    );

    let retry = portal_call(&router, "POST", "/v1/portal/requests", &cookie, Some(body)).await;
    assert_eq!(retry.status, 201, "{}", retry.text);
}

#[tokio::test]
async fn redemption_preserves_pool_capacity_and_does_not_spend_the_link_on_timeout() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let id = candidate(&app, &acme, acme.unit, &unique_email("redemption-timeout")).await;
    let token = last_token(&sender, "acme");

    // Observe contention from outside the two-slot API pool.
    let mut settings = app.test_db.settings();
    settings.max_connections = 2;
    let pool = ats_core::db::connect(&settings).await.unwrap();
    let router = ats_api::app::router(
        common::state(pool)
            .with_clock(app.clock.clone())
            .with_auth(ats_api::app::AuthConfig {
                public_origin: Some(common::ORIGIN.to_owned()),
                ..ats_api::app::AuthConfig::default()
            })
            .with_portal_wait(Duration::from_millis(50)),
        ats_api::app::LayerConfig::default(),
    );
    let mut writer = testing::tenant_tx(&app.pool, acme.id).await;
    testing::try_execute(
        &mut writer,
        "UPDATE candidates SET full_name = 'Updated Name' WHERE organization_id = $1 AND id = $2",
        acme.id.as_uuid(),
        uuid::Uuid::parse_str(&id).unwrap(),
    )
    .await
    .expect("update the candidate");
    let pid = testing::backend_pid(&mut writer).await;

    let first = redeem(&router, &token);
    tokio::pin!(first);
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::select! {
            response = &mut first => panic!("redemption completed before waiting: {}", response.text),
            () = testing::until_someone_waits_on(&app.pool, pid) => {}
        }
        tokio::select! {
            response = &mut first => panic!("redemption completed before the capacity check: {}", response.text),
            () = async {
                let excess = redeem(&router, &token).await;
                common::team::assert_problem(&excess, 503, "service-unavailable");
                assert!(!excess.headers.contains_key("set-cookie"));
                let ready = common::get(&router, "/readyz").await;
                assert_eq!(ready.status, 200, "{}", ready.text);
            } => {}
        }
        let response = first.await;
        common::team::assert_problem(&response, 503, "service-unavailable");
        assert!(response.headers.contains_key("retry-after"));
        assert!(!response.headers.contains_key("set-cookie"));
    })
    .await
    .expect("redemption is bounded and leaves a connection free while the candidate is locked");
    writer.commit().await.unwrap();

    let retry = redeem(&router, &token).await;
    assert_eq!(retry.status, 200, "{}", retry.text);
    assert_eq!(retry.json()["candidate"]["full_name"], "Updated Name");
    assert!(!retry.portal_cookie().is_empty());
}

#[tokio::test]
async fn sign_in_after_link_consumption_requires_a_new_link_if_the_overview_times_out() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let id = candidate(&app, &acme, acme.unit, &unique_email("overview-timeout")).await;
    let token = last_token(&sender, "acme");
    let candidate_id = uuid::Uuid::parse_str(&id).unwrap();

    // Hold the live link to pause redemption after it shares the candidate lock. Queue a
    // candidate writer before releasing the link, so it can run before the overview's recheck.
    let mut holder = share_candidate(&app, &acme, &id).await;
    testing::try_execute(
        &mut holder,
        "SELECT 1 FROM portal_links WHERE organization_id = $1 AND candidate_id = $2
           AND used_at IS NULL FOR UPDATE",
        acme.id.as_uuid(),
        candidate_id,
    )
    .await
    .expect("lock the link");
    let pid = testing::backend_pid(&mut holder).await;
    let sign_in = redeem(&app.router, &token);
    tokio::pin!(sign_in);
    tokio::select! {
        response = &mut sign_in => panic!("sign-in completed before waiting: {}", response.text),
        waiting = tokio::time::timeout(Duration::from_secs(5), testing::until_someone_waits_on(&app.pool, pid)) => {
            waiting.expect("redemption waits on the held link");
        }
    }

    let mut writer = testing::tenant_tx(&app.pool, acme.id).await;
    let write = testing::try_execute(
        &mut writer,
        "UPDATE candidates SET full_name = 'Updated Name' WHERE organization_id = $1 AND id = $2",
        acme.id.as_uuid(),
        candidate_id,
    );
    let mut write = std::pin::pin!(write);
    tokio::select! {
        result = &mut write => panic!("the writer did not queue: {result:?}"),
        waiting = tokio::time::timeout(Duration::from_secs(5), testing::until_waiters_on(&app.pool, pid, 2)) => {
            waiting.expect("the writer queues behind the candidate lock");
        }
    }
    holder.commit().await.unwrap();

    let response = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::select! {
            response = &mut sign_in => panic!("sign-in completed before the writer: {}", response.text),
            result = &mut write => assert_eq!(result.unwrap(), 1),
        }
        sign_in.await
    })
    .await
    .expect("the overview times out while the candidate is still locked");
    common::team::assert_problem(&response, 503, "portal-link-consumed");
    assert!(!response.headers.contains_key("set-cookie"));
    assert!(!response.headers.contains_key("retry-after"));

    // The original redemption committed even though the browser got no cookie.
    common::team::assert_problem(&redeem(&app.router, &token).await, 400, "invalid-token");
    let sessions = testing::snapshot(&app.pool, "portal_sessions").await;
    assert_eq!(sessions.iter().filter(|row| row.contains(&id)).count(), 1);
}

#[tokio::test]
async fn two_concurrent_redemptions_of_one_token_open_exactly_one_session() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let email = unique_email("race");
    let id = candidate(&app, &acme, acme.unit, &email).await;
    request_link(&app, "acme", &email, &next_peer()).await;
    let token = last_token(&sender, "acme");

    // Hold the link's row so both redemptions reach it before either can use it.
    let mut holder = testing::tenant_tx(&app.pool, acme.id).await;
    let candidate_id = uuid::Uuid::parse_str(&id).unwrap();
    testing::try_execute(
        &mut holder,
        "SELECT 1 FROM portal_links WHERE organization_id = $1 AND candidate_id = $2
           AND used_at IS NULL FOR UPDATE",
        acme.id.as_uuid(),
        candidate_id,
    )
    .await
    .expect("lock the link");
    let pid = testing::backend_pid(&mut holder).await;
    let racers: Vec<_> = (0..2)
        .map(|_| {
            let router = app.router.clone();
            let token = token.clone();
            tokio::spawn(async move { redeem(&router, &token).await.status.as_u16() })
        })
        .collect();
    testing::until_waiters_on(&app.pool, pid, 2).await;
    holder.commit().await.unwrap();
    let mut statuses = Vec::new();
    for racer in racers {
        statuses.push(racer.await.unwrap());
    }
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 400]);
    let sessions = testing::snapshot(&app.pool, "portal_sessions").await;
    assert_eq!(
        sessions.iter().filter(|row| row.contains(&id)).count(),
        1,
        "{sessions:?}"
    );
}

#[tokio::test]
async fn every_unsafe_portal_request_needs_the_public_origin() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let email = unique_email("csrf");
    candidate(&app, &acme, acme.unit, &email).await;
    request_link(&app, "acme", &email, &next_peer()).await;
    let token = last_token(&sender, "acme");
    let sent_before = sender.sent().len();

    let without_origin = |method: &str, uri: &str, cookie: Option<&str>, body: Option<Value>| {
        let mut builder = Request::builder()
            .method(axum::http::Method::from_bytes(method.as_bytes()).unwrap())
            .uri(uri)
            .header("content-type", "application/json");
        if let Some(cookie) = cookie {
            builder = builder.header("cookie", format!("__Host-veytor_portal={cookie}"));
        }
        let request = builder
            .body(Body::from(body.unwrap_or(json!({})).to_string()))
            .unwrap();
        common::from_peer(request, &next_peer())
    };
    let link = common::send(
        &app.router,
        without_origin(
            "POST",
            "/v1/portal/links",
            None,
            Some(json!({ "organization_slug": "acme", "email": email })),
        ),
    )
    .await;
    common::team::assert_problem(&link, 403, "csrf-rejected");
    app.background.idle().await;
    assert_eq!(sender.sent().len(), sent_before, "nothing was sent");
    let session = common::send(
        &app.router,
        without_origin(
            "POST",
            "/v1/portal/sessions",
            None,
            Some(json!({ "token": token })),
        ),
    )
    .await;
    common::team::assert_problem(&session, 403, "csrf-rejected");

    // The link still works; the session's unsafe requests need the origin too.
    let cookie = redeem(&app.router, &token).await.portal_cookie();
    for (method, uri, body) in [
        (
            "PUT",
            "/v1/portal/consents/ai_scoring",
            Some(json!({ "action": "withdraw", "notice_version": 1, "notice_sha256": "x" })),
        ),
        ("DELETE", "/v1/portal/sessions/current", None),
    ] {
        let response = common::send(
            &app.router,
            without_origin(method, uri, Some(&cookie), body),
        )
        .await;
        common::team::assert_problem(&response, 403, "csrf-rejected");
    }
    let still = portal_call(&app.router, "GET", "/v1/portal/me", &cookie, None).await;
    assert_eq!(still.status, 200, "{}", still.text);
}

#[tokio::test]
async fn link_requests_are_limited_per_client_address() {
    let app = AuthApp::with_email(Arc::new(RecordingEmailSender::new())).await;
    let peer = next_peer();
    for _ in 0..20 {
        let response = request_link(&app, "nobody", &unique_email("x"), &peer).await;
        assert_eq!(response.status, 202, "{}", response.text);
    }
    let limited = request_link(&app, "nobody", &unique_email("x"), &peer).await;
    common::team::assert_problem(&limited, 429, "rate-limited");
    assert!(limited.headers.contains_key("retry-after"));
    let other = request_link(&app, "nobody", &unique_email("x"), &next_peer()).await;
    assert_eq!(other.status, 202);
}

/// The response with its headers apart from `Date` and the trace ID.
fn comparable(response: &TestResponse) -> (u16, BTreeMap<String, String>, String) {
    let headers = response
        .headers
        .iter()
        .filter(|(name, _)| !matches!(name.as_str(), "date" | "x-request-id"))
        .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_owned()))
        .collect();
    (response.status.as_u16(), headers, response.text.clone())
}

/// AC 3: five cases, one answer, and no log line with an email.
#[tokio::test]
async fn every_link_request_answers_the_same_whatever_the_account() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let second_unit = testing::create_business_unit(&app.pool, acme.id, "Acme Two").await;
    let anonymized = unique_email("gone");
    let shared = unique_email("shared");
    let limited = unique_email("limited");
    let unknown = unique_email("unknown");
    let gone_id = candidate(&app, &acme, acme.unit, &anonymized).await;
    testing::anonymize_candidate(
        &app.pool,
        ats_core::ids::CandidateId::from_uuid(uuid::Uuid::parse_str(&gone_id).unwrap()),
        common::start_time(),
    )
    .await;
    candidate(&app, &acme, acme.unit, &shared).await;
    candidate(&app, &acme, second_unit, &shared).await;
    candidate(&app, &acme, acme.unit, &limited).await;
    for _ in 0..3 {
        request_link(&app, "acme", &limited, &next_peer()).await;
    }
    let sent_before = sender.sent().len();

    let logs = CapturedLogs::default();
    let responses = {
        let _guard = logs.install();
        let mut responses = Vec::new();
        for (slug, email) in [
            ("nobody", unknown.as_str()),
            ("acme", unknown.as_str()),
            ("acme", anonymized.as_str()),
            ("acme", shared.as_str()),
            ("acme", limited.as_str()),
        ] {
            responses.push(request_link(&app, slug, email, &next_peer()).await);
        }
        responses
    };
    let first = comparable(&responses[0]);
    assert_eq!(first.0, 202);
    assert_eq!(first.2, "");
    for response in &responses {
        assert_eq!(comparable(response), first);
    }
    // Only the shared address got links: one per unit.
    let sent = sender.sent();
    let new: Vec<String> = sent[sent_before..]
        .iter()
        .map(|r| r.email.to()[0].address().to_owned())
        .collect();
    assert_eq!(new, [shared.clone(), shared.clone()]);

    let logs = logs.contents();
    assert!(logs.contains("portal.link.requested"), "{logs}");
    for email in [&unknown, &anonymized, &shared, &limited] {
        assert!(
            !logs.contains(email.as_str()),
            "a log line names {email}:\n{logs}"
        );
        let local = email.split('@').next().unwrap();
        assert!(!logs.contains(local), "a log line names {local}:\n{logs}");
    }
}

/// Waits on a test-controlled gate before sending, and says when a send began.
struct GatedSender {
    gate: Semaphore,
    entered: Notify,
    inner: RecordingEmailSender,
}

impl EmailSender for GatedSender {
    fn send(&self, email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
        Box::pin(async move {
            self.entered.notify_one();
            let _permit = self.gate.acquire().await.expect("the gate stays open");
            self.inner.send(email).await
        })
    }
}

/// AC 3: the `202` arrives while the email of an existing candidate cannot be sent yet, so the
/// response time cannot depend on the account.
#[tokio::test]
async fn the_answer_comes_before_the_lookup_and_the_email_finish() {
    let sender = Arc::new(GatedSender {
        gate: Semaphore::new(0),
        entered: Notify::new(),
        inner: RecordingEmailSender::new(),
    });
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let email = unique_email("slow");
    // The privacy notice of the new candidate is the first send: let it through.
    sender.gate.add_permits(1);
    candidate(&app, &acme, acme.unit, &email).await;
    assert_eq!(sender.inner.sent().len(), 1);

    let body = json!({ "organization_slug": "acme", "email": email });
    let response = common::send(
        &app.router,
        portal_request("POST", "/v1/portal/links", None, Some(&body), &next_peer()),
    )
    .await;
    assert_eq!(response.status, 202, "{}", response.text);
    assert_eq!(response.text, "");
    // The background work reached the sender and is held there.
    sender.entered.notified().await;
    assert_eq!(app.background.running(), 1);
    assert_eq!(
        sender.inner.sent().len(),
        1,
        "nothing sent before the release"
    );

    sender.gate.add_permits(1);
    app.background.idle().await;
    assert_eq!(sender.inner.sent().len(), 2);
}

/// The count of the address counter of (`slug`, `email`), read in the window table.
async fn address_count(app: &AuthApp, slug: &str, email: &str) -> u64 {
    let key: String = address_counter_key(slug, email)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    testing::snapshot(&app.pool, "password_reset_windows")
        .await
        .iter()
        .map(|row| serde_json::from_str::<Value>(row).unwrap())
        .find(|row| row["key_hash"].as_str() == Some(&format!("\\x{key}")))
        .map_or(0, |row| row["count"].as_u64().unwrap())
}

/// AC 3: an unknown address reaches its hourly limit after exactly as many requests as a known
/// one, because the counter is keyed on what was submitted.
#[tokio::test]
async fn unknown_and_known_addresses_reach_the_limit_after_the_same_requests() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let known = unique_email("known");
    let unknown = unique_email("unknown");
    candidate(&app, &acme, acme.unit, &known).await;
    let notices = sender.sent().len();

    for round in 1..=5u64 {
        request_link(&app, "acme", &known, &next_peer()).await;
        request_link(&app, "acme", &unknown, &next_peer()).await;
        let expected = round.min(3);
        assert_eq!(
            address_count(&app, "acme", &known).await,
            expected,
            "round {round}"
        );
        assert_eq!(
            address_count(&app, "acme", &unknown).await,
            expected,
            "round {round}"
        );
    }
    assert_eq!(
        sender.sent().len() - notices,
        3,
        "three links to the known address"
    );
}

/// The operations that need no credential (as in `auth_coverage.rs`).
const PUBLIC: [(&str, &str); 52] = [
    ("post", "/v1/assessments/current/start"),
    ("put", "/v1/assessments/current/answers/{item_id}"),
    ("post", "/v1/assessments/current/submit"),
    ("get", "/v1/assessments/current"),
    ("get", "/v1/assessments/current/submit-status"),
    // Authenticated by the token of the interview link (AI interviewer spec §7.5).
    ("get", "/v1/interview-room"),
    ("post", "/v1/interview-room/consent"),
    ("post", "/v1/interview-room/opt-out"),
    ("post", "/v1/interview-room/attempts"),
    ("post", "/v1/interview-room/attempts/{attempt_id}/answers"),
    ("post", "/v1/interview-room/attempts/{attempt_id}/end"),
    ("put", "/v1/interview-room/attempts/{attempt_id}/recording"),
    // Authenticated by the token of the screening link (screening spec §7.13).
    ("get", "/v1/screening/current"),
    // Authenticated by the token of the offer link (offers spec §7.6).
    ("get", "/v1/offers/current"),
    ("post", "/v1/offers/current/accept"),
    ("post", "/v1/offers/current/decline"),
    (
        "post",
        "/v1/public/organizations/{organization_slug}/application-codes",
    ),
    (
        "post",
        "/v1/public/organizations/{organization_slug}/jobs/{job_id}/applications",
    ),
    ("get", "/healthz"),
    ("get", "/readyz"),
    ("get", "/openapi.json"),
    ("get", "/v1/files/{token}"),
    ("get", "/v1/export-files/interview-recording/{token}"),
    ("post", "/v1/auth/sessions"),
    ("delete", "/v1/auth/sessions/current"),
    ("post", "/v1/auth/password-reset"),
    ("post", "/v1/auth/password-reset/confirm"),
    ("post", "/v1/invitations/lookup"),
    ("post", "/v1/invitations/accept"),
    ("get", "/v1/edition"),
    ("post", "/v1/auth/sso/start"),
    ("get", "/v1/auth/sso/callback"),
    ("get", "/v1/countries"),
    ("get", "/v1/countries/{country_code}/privacy-profile"),
    ("get", "/v1/countries/{country_code}/job-profile"),
    ("post", "/v1/portal/links"),
    ("post", "/v1/portal/sessions"),
    ("post", "/v1/portal/application-confirmations"),
    ("get", "/v1/portal/capabilities"),
    ("post", "/v1/portal/codes"),
    ("post", "/v1/portal/codes/verify"),
    ("post", "/v1/portal/codes/recover"),
    ("post", "/v1/portal/codes/select"),
    ("delete", "/v1/portal/sessions/current"),
    ("get", "/v1/public/organizations/{organization_slug}/jobs"),
    (
        "get",
        "/v1/public/organizations/{organization_slug}/jobs/{job_id}",
    ),
    (
        "get",
        "/v1/public/organizations/{organization_slug}/jobs/{job_id}/application-form",
    ),
    (
        "get",
        "/v1/public/organizations/{organization_slug}/career-sites",
    ),
    (
        "get",
        "/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}",
    ),
    (
        "get",
        "/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}/talent-pool-form",
    ),
    (
        "post",
        "/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}/talent-pool-submissions",
    ),
    (
        "get",
        "/v1/public/organizations/{organization_slug}/feeds/jobs.xml",
    ),
];

const METHODS: [&str; 5] = ["get", "post", "put", "patch", "delete"];

/// AC 6, over every operation registered on the router.
#[tokio::test]
async fn portal_and_staff_sessions_never_open_each_others_routes() {
    let app = AuthApp::with_email(Arc::new(RecordingEmailSender::new())).await;
    let acme = org(&app, "acme").await;
    let candidate_id = ats_core::ids::CandidateId::from_uuid(
        uuid::Uuid::parse_str(&candidate(&app, &acme, acme.unit, &unique_email("sep")).await)
            .unwrap(),
    );
    let (_, portal) = common::portal::insert_portal_session(
        &app.pool,
        acme.id,
        acme.unit,
        candidate_id,
        "evidence@ats.veytor.test",
        common::start_time(),
    )
    .await;
    let portal = portal.cookie_value().to_owned();
    let staff = acme.owner_token.clone();

    let doc = serde_json::to_value(openapi::served_document()).unwrap();
    let mut checked = 0;
    for (path, item) in doc["paths"].as_object().unwrap() {
        for method in METHODS {
            if item.get(method).is_none() {
                continue;
            }
            let uri = path.replace("{purpose}", "ai_scoring");
            let uri = uri
                .split('/')
                .map(|s| {
                    if s.starts_with('{') {
                        "00000000-0000-4000-8000-000000000000"
                    } else {
                        s
                    }
                })
                .collect::<Vec<_>>()
                .join("/");
            let is_portal = path.starts_with("/v1/portal/");
            let public = PUBLIC.contains(&(method, path.as_str()));
            let request = |cookies: &[(&str, &str)], bearer: bool| {
                let mut builder = Request::builder()
                    .method(
                        axum::http::Method::from_bytes(method.to_uppercase().as_bytes()).unwrap(),
                    )
                    .uri(&uri)
                    .header("origin", common::ORIGIN)
                    .header("content-type", "application/json");
                let cookie = cookies
                    .iter()
                    .map(|(name, value)| format!("{name}={value}"))
                    .collect::<Vec<_>>()
                    .join("; ");
                if !cookie.is_empty() {
                    builder = builder.header("cookie", cookie);
                }
                if bearer {
                    builder = builder.header("authorization", "Bearer tlv_not_a_key");
                }
                common::from_peer(builder.body(Body::from("{}")).unwrap(), &next_peer())
            };
            let what = format!("{method} {path}");
            if is_portal && !public {
                // A staff session is not a portal session.
                let response = common::send(
                    &app.router,
                    request(&[("__Host-veytor_session", &staff)], false),
                )
                .await;
                common::team::assert_problem(&response, 401, "unauthenticated");
                // A portal session opens it, but never with a Bearer key.
                let response = common::send(
                    &app.router,
                    request(&[("__Host-veytor_portal", &portal)], false),
                )
                .await;
                assert_ne!(response.status, 401, "{what}: {}", response.text);
                let response = common::send(
                    &app.router,
                    request(&[("__Host-veytor_portal", &portal)], true),
                )
                .await;
                common::team::assert_problem(&response, 401, "unauthenticated");
                checked += 1;
            } else if is_portal {
                // The public portal routes refuse a Bearer key too (sign-out always succeeds).
                let response = common::send(
                    &app.router,
                    request(&[("__Host-veytor_portal", &portal)], true),
                )
                .await;
                if method == "delete" {
                    assert_eq!(response.status, 204, "{what}");
                } else {
                    common::team::assert_problem(&response, 401, "unauthenticated");
                }
                checked += 1;
            } else if path == "/v1/calendar/oauth/callback" {
                // The provider sends the user's browser here (interview scheduling spec §7.3):
                // to a portal session it answers as to no session, and stores nothing.
                let response = common::send(
                    &app.router,
                    request(&[("__Host-veytor_portal", &portal)], false),
                )
                .await;
                assert_eq!(response.status, 303, "{what}: {}", response.text);
                assert_eq!(
                    response.headers["location"],
                    "/settings/calendar?result=expired"
                );
                let stored = ats_core::testing::system_scalar(
                    &app.pool,
                    "SELECT ((SELECT count(*) FROM calendar_connections)
                          + (SELECT count(*) FROM calendar_oauth_requests))::text",
                )
                .await;
                assert_eq!(stored.as_deref(), Some("0"), "{what}");
                checked += 1;
            } else if !public {
                // A portal session is not a staff session.
                let response = common::send(
                    &app.router,
                    request(&[("__Host-veytor_portal", &portal)], false),
                )
                .await;
                assert_eq!(response.status, 401, "{what}: {}", response.text);
                checked += 1;
            }
        }
    }
    assert!(checked > 30, "{checked}");
    app.background.idle().await;

    // Neither session ended the other: a portal sign-out leaves the staff session alone.
    let staff_me = common::me(&app.router, &staff).await;
    assert_eq!(staff_me.status, 200, "{}", staff_me.text);
    let out = common::send(
        &app.router,
        portal_request(
            "DELETE",
            "/v1/portal/sessions/current",
            None,
            None,
            common::PEER,
        ),
    )
    .await;
    assert_eq!(out.status, 204);
    let portal_me = portal_call(&app.router, "GET", "/v1/portal/me", &portal, None).await;
    assert_eq!(portal_me.status, 200, "{}", portal_me.text);
}

#[test]
fn create_portal_session_documents_recovery_before_and_after_link_consumption() {
    let doc: Value = serde_json::from_str(&openapi::to_json()).unwrap();
    let response = &doc["paths"]["/v1/portal/sessions"]["post"]["responses"]["503"];
    let description = response["description"].as_str().unwrap();
    assert!(
        description.contains("retry with the same link"),
        "{description}"
    );
    assert!(
        description.contains("portal-link-consumed"),
        "{description}"
    );
    assert!(description.contains("request a new link"), "{description}");
}

/// Every portal operation that checks a session can answer the retryable `503` when the
/// candidate stays locked or portal admission is full, so the contract lists it (REL-04).
#[test]
fn every_portal_session_operation_documents_the_retryable_503() {
    const SESSION_OPERATIONS: [&str; 10] = [
        "requestPortalLink",
        "createPortalSession",
        "deleteCurrentPortalSession",
        "getPortalMe",
        "putPortalConsent",
        "getPortalConsentReceipt",
        "createPortalPrivacyRequest",
        "getPortalPrivacyRequest",
        "erasePortalCandidate",
        "downloadPortalExport",
    ];
    let doc: Value = serde_json::from_str(&openapi::to_json()).unwrap();
    let mut found = BTreeMap::new();
    for item in doc["paths"].as_object().unwrap().values() {
        for operation in item.as_object().unwrap().values() {
            let Some(id) = operation["operationId"].as_str() else {
                continue;
            };
            if SESSION_OPERATIONS.contains(&id) {
                found.insert(id, operation["responses"]["503"].clone());
            }
        }
    }
    assert_eq!(found.len(), SESSION_OPERATIONS.len(), "{found:?}");
    for (id, response) in found {
        assert!(
            response["content"]["application/problem+json"].is_object(),
            "{id} documents 503 as Problem Details: {response}"
        );
    }
}

#[tokio::test]
async fn key_change_notices_reach_the_other_email_without_values_or_tokens() {
    let sender = MailpitSender::new();
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let old_email = unique_email("old-key");
    let new_email = unique_email("new-key");
    let created = create_candidate(
        &app,
        &acme.owner_token,
        acme.unit,
        json!({ "full_name": "Ana Souza", "email": old_email, "phone": "+5511987654321" }),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let id = created.json()["id"].as_str().unwrap().to_owned();
    let path = format!("/v1/business-units/{}/candidates/{id}", acme.unit);
    let updated = call(
        &app.router,
        "PATCH",
        &path,
        &acme.owner_token,
        Some(json!({ "email": new_email, "phone": "+5511987654322" })),
    )
    .await;
    assert_eq!(updated.status, 200, "{}", updated.text);
    app.background.idle().await;

    let mut changed = Vec::new();
    for (message_id, to) in sender.sent() {
        let message = sender
            .mailpit
            .find_by_message_id(&message_id, MAIL_WAIT)
            .await;
        if !message.subject.contains("contact key changed") {
            continue;
        }
        assert!(!message.text.contains(old_email.as_str()));
        assert!(!message.text.contains(new_email.as_str()));
        assert!(!message.text.contains("+5511987654322"));
        assert!(!message.text.contains("#token"));
        assert!(message.text.contains("/privacy/acme"));
        changed.push(to);
    }
    changed.sort();
    let mut expected = vec![old_email, new_email];
    expected.sort();
    assert_eq!(changed, expected);
}
