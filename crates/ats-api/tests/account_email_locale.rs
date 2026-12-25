//! The invitation and password reset emails follow the interface language of the request
//! (`locale`: `en-US` or `pt-BR`; absent means `en-US`), end to end through Mailpit.

mod common;

use ats_core::auth::account_emails::AccountEmail;
use ats_core::country_packs::NoticeLocale;
use serde_json::{Value, json};

use ats_core::testing;
use common::AuthApp;
use common::team::{MailpitSender, OWNER_EMAIL, assert_problem, link_token, org};

const ACCEPT_PATH: &str = "/auth/accept-invitation";
const RESET_PATH: &str = "/auth/reset-password";

async fn mailpit_app() -> (AuthApp, std::sync::Arc<MailpitSender>) {
    let sender = MailpitSender::new();
    (AuthApp::with_email(sender.clone()).await, sender)
}

/// The subject and text of the newest message, found by its own Message-ID.
async fn last_message(sender: &MailpitSender) -> (String, String) {
    let message = sender.last().await;
    (message.subject, message.text.replace("\r\n", "\n"))
}

/// The subject and the greeting of a template, so that no translated text is repeated here.
fn expected(email: AccountEmail, locale: NoticeLocale) -> (String, String) {
    let values = [("organization_name", "acme Inc."), ("name", "Owner")];
    let (subject, body) = email.render(locale, &values);
    let greeting = body.lines().next().unwrap().split("Owner").next().unwrap();
    (subject, greeting.to_owned())
}

fn assert_written_in(message: &(String, String), email: AccountEmail, locale: NoticeLocale) {
    let (subject, greeting) = expected(email, locale);
    assert_eq!(message.0, subject);
    assert!(message.1.starts_with(&greeting), "{}", message.1);
}

async fn post(app: &AuthApp, token: &str, uri: &str, body: Option<Value>) -> common::TestResponse {
    common::call(&app.router, "POST", uri, token, body).await
}

async fn request_reset(
    app: &AuthApp,
    slug: &str,
    email: &str,
    locale: &str,
) -> common::TestResponse {
    let request = common::from_peer(
        common::session_request(
            "POST",
            "/v1/auth/password-reset",
            None,
            Some(&json!({ "organization_slug": slug, "email": email, "locale": locale })),
        ),
        common::PEER,
    );
    let response = common::send(&app.router, request).await;
    app.background.idle().await;
    response
}

#[tokio::test]
async fn an_invitation_and_its_resends_follow_the_locale_of_each_request() {
    let (app, sender) = mailpit_app().await;
    let acme = org(&app, "acme").await;

    let created = post(
        &app,
        &acme.owner_token,
        "/v1/invitations",
        Some(json!({ "email": "bia@example.com", "org_role": "admin", "locale": "pt-BR" })),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let message = last_message(&sender).await;
    assert_written_in(&message, AccountEmail::Invitation, NoticeLocale::PtBr);
    link_token(&message.1, ACCEPT_PATH);

    let resend = format!(
        "/v1/invitations/{}/resend",
        created.json()["id"].as_str().unwrap()
    );
    // A resend without a body, or without a locale, is `en-US`, whatever the creation used.
    for body in [None, Some(json!({})), Some(json!({ "locale": "en-US" }))] {
        let resent = post(&app, &acme.owner_token, &resend, body).await;
        assert_eq!(resent.status, 200, "{}", resent.text);
        let message = last_message(&sender).await;
        assert_written_in(&message, AccountEmail::Invitation, NoticeLocale::EnUs);
        link_token(&message.1, ACCEPT_PATH);
    }

    let resent = post(
        &app,
        &acme.owner_token,
        &resend,
        Some(json!({ "locale": "pt-BR" })),
    )
    .await;
    assert_eq!(resent.status, 200, "{}", resent.text);
    let message = last_message(&sender).await;
    assert_written_in(&message, AccountEmail::Invitation, NoticeLocale::PtBr);
}

#[tokio::test]
async fn a_password_reset_follows_the_locale_of_the_request() {
    let (app, sender) = mailpit_app().await;
    org(&app, "acme").await;

    assert_ne!(
        expected(AccountEmail::PasswordReset, NoticeLocale::PtBr),
        expected(AccountEmail::PasswordReset, NoticeLocale::EnUs)
    );
    for (tag, locale) in [("pt-BR", NoticeLocale::PtBr), ("en-US", NoticeLocale::EnUs)] {
        let response = request_reset(&app, "acme", OWNER_EMAIL, tag).await;
        assert_eq!(response.status, 202, "{}", response.text);
        let message = last_message(&sender).await;
        assert_written_in(&message, AccountEmail::PasswordReset, locale);
        link_token(&message.1, RESET_PATH);
    }
}

/// An unsupported locale is refused while the request is parsed: the same answer for a known and
/// an unknown account, nothing counted by the throttle, and nothing sent.
#[tokio::test]
async fn an_unsupported_locale_is_refused_before_anything_happens() {
    let (app, sender) = mailpit_app().await;
    let acme = org(&app, "acme").await;
    let windows = testing::snapshot(&app.pool, "password_reset_windows").await;

    let known = request_reset(&app, "acme", OWNER_EMAIL, "fr-FR").await;
    let unknown = request_reset(&app, "nobody", "nobody@example.com", "fr-FR").await;
    for response in [&known, &unknown] {
        assert_problem(response, 422, "validation-failed");
    }
    assert_eq!(known.json()["errors"], unknown.json()["errors"]);
    assert_eq!(known.json()["errors"][0]["pointer"], "/locale");
    assert_eq!(
        testing::snapshot(&app.pool, "password_reset_windows").await,
        windows
    );

    let created = post(
        &app,
        &acme.owner_token,
        "/v1/invitations",
        Some(json!({ "email": "bia@example.com", "org_role": "admin", "locale": "pt-br" })),
    )
    .await;
    assert_problem(&created, 422, "validation-failed");
    let resend = format!("/v1/invitations/{}/resend", uuid::Uuid::new_v4());
    let resent = post(
        &app,
        &acme.owner_token,
        &resend,
        Some(json!({ "locale": "es" })),
    )
    .await;
    assert_problem(&resent, 422, "validation-failed");

    assert!(testing::snapshot(&app.pool, "invitations").await.is_empty());
    assert!(sender.sent().is_empty());
}
