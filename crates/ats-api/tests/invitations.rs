//! ATS-001 S6, invitations (spec §7.5) on a real PostgreSQL 17 database as a role that cannot
//! bypass row-level security:
//!
//! - AC 1: the invitation endpoints with every rule and error of §7.5, including the owner-only
//!   invitations;
//! - AC 2: the invitation email arrives in Mailpit, found by its `Message-ID`, with the token in
//!   the link's fragment; accepting creates an active user with the intended role and
//!   memberships and signs them in; reusing, resending, revoking, and expiring the link (on the
//!   injectable clock) each behave as §7.5 says;
//! - AC 6: `client_reviewer` is `403 enterprise-feature` in the Community build, while
//!   `is_external_client` can still be set;
//! - AC 8: `accept` and `lookup` with a missing or foreign `Origin` are `403 csrf-rejected`,
//!   create no user, set no cookie, and leave the invitation usable.

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::Clock;
use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::email::{
    BoxFuture, EmailError, EmailSender, OutboundEmail, RecordingEmailSender, SentEmail,
};
use ats_core::testing;
use axum::body::Body;
use axum::http::Request;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use common::team::{
    self, HeldSend, HoldingSender, MailpitSender, OWNER_EMAIL, Org, accept, assert_problem,
    error_codes, invite, link_token, lookup, org, recorded_token,
};
use common::{AuthApp, CapturedLogs, ORIGIN};

const ACCEPT_PATH: &str = "/auth/accept-invitation";
const PASSWORD: &str = "a long new password";

async fn recording_app() -> (AuthApp, Arc<RecordingEmailSender>) {
    let sender = Arc::new(RecordingEmailSender::new());
    (AuthApp::with_email(sender.clone()).await, sender)
}

fn ids(list: &Value, key: &str) -> Vec<String> {
    list[key]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap().to_owned())
        .collect()
}

/// AC 2, end to end through Mailpit: the email, the link, the lookup, the acceptance, and reuse.
#[tokio::test]
async fn an_invitation_email_arrives_and_accepting_it_signs_the_new_member_in() {
    let sender = MailpitSender::new();
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let brazil = testing::create_business_unit(&app.pool, acme.id, "Acme Brazil").await;

    let invited = invite(
        &app,
        &acme.owner_token,
        "  Rita.Recruiter@Example.COM ",
        "member",
        json!([{ "business_unit_id": brazil, "role": "recruiter" }]),
    )
    .await;
    assert_eq!(invited.status, 201, "{}", invited.text);
    let invitation = invited.json();
    assert_eq!(invitation["email"], "rita.recruiter@example.com");
    assert_eq!(invitation["org_role"], "member");
    assert_eq!(
        invitation["memberships"],
        json!([{ "business_unit_id": brazil.to_string(), "role": "recruiter" }])
    );
    assert_eq!(invitation["invited_by"], acme.owner.to_string());
    assert_eq!(invitation["expired"], false);
    assert_eq!(invitation["sent_at"], "2026-11-30T10:00:00Z");
    assert_eq!(invitation["expires_at"], "2026-12-07T10:00:00Z");
    assert!(invitation.get("token").is_none(), "{invitation}");

    // Found by its own Message-ID, never as "the latest message".
    let (message_id, to) = sender.sent().pop().unwrap();
    assert_eq!(to, "rita.recruiter@example.com");
    let message = sender
        .mailpit
        .find_by_message_id(&message_id, team::MAIL_WAIT)
        .await;
    assert_eq!(message.to[0].address, "rita.recruiter@example.com");
    assert_eq!(message.subject, "Join acme Inc. on Veytor");
    let token = link_token(&message.text, ACCEPT_PATH);
    // One key per issuance: the invitation, its send time, and a random issuance ID.
    let key = &message.header("X-Veytor-Idempotency-Key")[0];
    let prefix = format!(
        "invitation.{}.{}.",
        invitation["id"].as_str().unwrap(),
        common::start_time().as_microsecond()
    );
    assert!(key.starts_with(&prefix), "{key}");
    assert!(uuid::Uuid::parse_str(&key[prefix.len()..]).is_ok(), "{key}");

    // Only the token's SHA-256 is stored: no column of any table holds the token.
    let rows = testing::snapshot(&app.pool, "invitations").await;
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].contains(&token), "{}", rows[0]);
    let bytes = base64_decode(&token);
    let hash: [u8; 32] = Sha256::digest(bytes).into();
    let stored: Vec<u8> = stored_hash(&app, "invitations").await;
    assert_eq!(stored, hash.to_vec());

    let preview = lookup(&app, &token).await;
    assert_eq!(preview.status, 200, "{}", preview.text);
    assert_eq!(
        preview.json(),
        json!({
            "organization_name": "acme Inc.",
            "organization_slug": "acme",
            "email": "rita.recruiter@example.com",
        })
    );
    assert_eq!(preview.headers["cache-control"], "no-store");

    let request = common::session_request(
        "POST",
        "/v1/invitations/accept",
        None,
        Some(&json!({
            "token": token,
            "display_name": "  Rita Recruiter ",
            "password": PASSWORD,
        })),
    );
    let accepted = common::send(&app.router, common::with_old_cookie(request, "session")).await;
    assert_eq!(accepted.status, 200, "{}", accepted.text);
    accepted.assert_sets_and_clears_old("session");
    let me = accepted.json();
    assert_eq!(me["user"]["email"], "rita.recruiter@example.com");
    assert_eq!(me["user"]["display_name"], "Rita Recruiter");
    assert_eq!(me["user"]["org_role"], "member");
    assert_eq!(me["organization"]["slug"], "acme");
    let units = me["business_units"].as_array().unwrap();
    assert_eq!(units.len(), 1, "{me}");
    assert_eq!(units[0]["id"], brazil.to_string());
    assert_eq!(units[0]["role"], "recruiter");
    let cookie = accepted.set_cookie().to_owned();
    assert!(
        cookie.ends_with("; HttpOnly; Secure; SameSite=Lax; Path=/"),
        "{cookie}"
    );
    let session = accepted.session_cookie();
    assert_eq!(common::me(&app.router, &session).await.status, 200);

    // The new account signs in with its password, and the link works once.
    let signed_in =
        common::sign_in(&app.router, "acme", "rita.recruiter@example.com", PASSWORD).await;
    assert_eq!(signed_in.status, 200, "{}", signed_in.text);
    assert_problem(
        &accept(&app, &token, "Someone Else", PASSWORD).await,
        400,
        "invalid-token",
    );
    assert_problem(&lookup(&app, &token).await, 400, "invalid-token");
    let pending = common::call(
        &app.router,
        "GET",
        "/v1/invitations",
        &acme.owner_token,
        None,
    )
    .await;
    assert_eq!(pending.json()["invitations"], json!([]));
}

fn base64_decode(token: &str) -> Vec<u8> {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(token)
        .unwrap()
}

async fn stored_hash(app: &AuthApp, table: &str) -> Vec<u8> {
    let rows = testing::snapshot(&app.pool, table).await;
    let row: Value = serde_json::from_str(&rows[0]).unwrap();
    let hex = row["token_hash"]
        .as_str()
        .unwrap()
        .trim_start_matches("\\x");
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

/// AC 2: a resend sends a new link and the old one stops working; a revoke ends the link; a
/// revoked invitation can no longer be resent or revoked.
#[tokio::test]
async fn resending_replaces_the_link_and_revoking_ends_it() {
    let sender = MailpitSender::new();
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let invitation = invite(
        &app,
        &acme.owner_token,
        "bo@example.com",
        "admin",
        json!([]),
    )
    .await;
    assert_eq!(invitation.status, 201, "{}", invitation.text);
    let id = invitation.json()["id"].as_str().unwrap().to_owned();
    let first = link_token(&sender.last().await.text, ACCEPT_PATH);

    app.clock.advance(Duration::from_secs(3600));
    let resent = common::call(
        &app.router,
        "POST",
        &format!("/v1/invitations/{id}/resend"),
        &acme.owner_token,
        None,
    )
    .await;
    assert_eq!(resent.status, 200, "{}", resent.text);
    assert_eq!(resent.json()["sent_at"], "2026-11-30T11:00:00Z");
    assert_eq!(resent.json()["expires_at"], "2026-12-07T11:00:00Z");
    assert_eq!(sender.sent().len(), 2);
    let second = link_token(&sender.last().await.text, ACCEPT_PATH);
    assert_ne!(first, second);
    assert_problem(&lookup(&app, &first).await, 400, "invalid-token");
    assert_problem(
        &accept(&app, &first, "Bo", PASSWORD).await,
        400,
        "invalid-token",
    );
    assert_eq!(lookup(&app, &second).await.status, 200);

    let revoked = common::call(
        &app.router,
        "DELETE",
        &format!("/v1/invitations/{id}"),
        &acme.owner_token,
        None,
    )
    .await;
    assert_eq!(revoked.status, 204, "{}", revoked.text);
    assert_problem(&lookup(&app, &second).await, 400, "invalid-token");
    assert_problem(
        &accept(&app, &second, "Bo", PASSWORD).await,
        400,
        "invalid-token",
    );
    for method in ["DELETE", "POST"] {
        let uri = if method == "POST" {
            format!("/v1/invitations/{id}/resend")
        } else {
            format!("/v1/invitations/{id}")
        };
        let again = common::call(&app.router, method, &uri, &acme.owner_token, None).await;
        assert_problem(&again, 404, "not-found");
    }
    assert_eq!(sender.sent().len(), 2, "nothing more was sent");
}

/// AC 2: a link expires 7 days after it was sent, on the injectable clock; the pending list marks
/// it, and a resend renews it.
#[tokio::test]
async fn a_link_expires_after_seven_days_and_a_resend_renews_it() {
    let (app, sender) = recording_app().await;
    let acme = org(&app, "acme").await;
    let invitation = invite(
        &app,
        &acme.owner_token,
        "cy@example.com",
        "member",
        json!([]),
    )
    .await;
    let id = invitation.json()["id"].as_str().unwrap().to_owned();
    let token = recorded_token(&sender, ACCEPT_PATH);

    app.clock.advance(Duration::from_secs(7 * 86400 - 1));
    assert_eq!(lookup(&app, &token).await.status, 200);
    app.clock.advance(Duration::from_secs(1));
    assert_problem(&lookup(&app, &token).await, 400, "invalid-token");
    assert_problem(
        &accept(&app, &token, "Cy", PASSWORD).await,
        400,
        "invalid-token",
    );
    // The owner's first session has idled out by now; they sign in again.
    let owner_token = testing::insert_session(&app.pool, acme.id, acme.owner, app.clock.now())
        .await
        .cookie_value()
        .to_owned();
    let list = common::call(&app.router, "GET", "/v1/invitations", &owner_token, None).await;
    assert_eq!(
        list.json()["invitations"][0]["expired"],
        true,
        "{}",
        list.text
    );

    let resent = common::call(
        &app.router,
        "POST",
        &format!("/v1/invitations/{id}/resend"),
        &owner_token,
        None,
    )
    .await;
    assert_eq!(resent.status, 200, "{}", resent.text);
    assert_eq!(resent.json()["expired"], false);
    let renewed = recorded_token(&sender, ACCEPT_PATH);
    assert_eq!(accept(&app, &renewed, "Cy", PASSWORD).await.status, 200);
}

/// §7.5: a re-invitation to an address with a pending invitation replaces it.
#[tokio::test]
async fn re_inviting_an_address_replaces_its_pending_invitation() {
    let (app, sender) = recording_app().await;
    let acme = org(&app, "acme").await;
    invite(
        &app,
        &acme.owner_token,
        "di@example.com",
        "member",
        json!([]),
    )
    .await;
    let first = recorded_token(&sender, ACCEPT_PATH);
    let second_invitation = invite(
        &app,
        &acme.owner_token,
        "DI@example.com",
        "admin",
        json!([]),
    )
    .await;
    assert_eq!(second_invitation.status, 201, "{}", second_invitation.text);
    let second = recorded_token(&sender, ACCEPT_PATH);
    assert_problem(&lookup(&app, &first).await, 400, "invalid-token");
    let list = common::call(
        &app.router,
        "GET",
        "/v1/invitations",
        &acme.owner_token,
        None,
    )
    .await;
    assert_eq!(
        ids(&list.json(), "invitations"),
        vec![second_invitation.json()["id"].as_str().unwrap().to_owned()]
    );
    let accepted = accept(&app, &second, "Di", PASSWORD).await;
    assert_eq!(accepted.json()["user"]["org_role"], "admin");
}

/// AC 1: who may invite whom, and every error of `POST /v1/invitations`.
#[tokio::test]
async fn inviting_follows_the_role_rules_and_reports_every_error() {
    let (app, sender) = recording_app().await;
    let acme = org(&app, "acme").await;
    let admin = testing::insert_user(
        &app.pool,
        acme.id,
        "admin@example.com",
        OrgRole::Admin,
        None,
    )
    .await;
    let admin_token = common::session_for(&app.pool, acme.id, admin).await;
    let recruiter =
        testing::insert_user(&app.pool, acme.id, "rec@example.com", OrgRole::Member, None).await;
    testing::insert_membership(
        &app.pool,
        acme.id,
        recruiter,
        acme.unit,
        BusinessUnitRole::Recruiter,
    )
    .await;
    let recruiter_token = common::session_for(&app.pool, acme.id, recruiter).await;
    let archived = testing::create_business_unit(&app.pool, acme.id, "Old unit").await;
    testing::set_business_unit_state(&app.pool, archived, true, false).await;
    let other = org(&app, "other").await;

    // Owners need `owners.manage`: an admin invites admins and members, never owners.
    assert_problem(
        &invite(
            &app,
            &admin_token,
            "new-owner@example.com",
            "owner",
            json!([]),
        )
        .await,
        403,
        "forbidden",
    );
    assert_eq!(
        invite(
            &app,
            &admin_token,
            "new-admin@example.com",
            "admin",
            json!([])
        )
        .await
        .status,
        201
    );
    assert_eq!(
        invite(
            &app,
            &acme.owner_token,
            "new-owner@example.com",
            "owner",
            json!([])
        )
        .await
        .status,
        201
    );
    // Re-inviting the address of a pending owner invitation would replace it, so it needs
    // `owners.manage` too, whatever the new role: the owner invitation stays pending.
    let pending_owner = ids(
        &common::call(
            &app.router,
            "GET",
            "/v1/invitations",
            &acme.owner_token,
            None,
        )
        .await
        .json(),
        "invitations",
    );
    for role in ["member", "admin"] {
        assert_problem(
            &invite(&app, &admin_token, "new-owner@example.com", role, json!([])).await,
            403,
            "forbidden",
        );
    }
    assert_eq!(
        ids(
            &common::call(
                &app.router,
                "GET",
                "/v1/invitations",
                &acme.owner_token,
                None
            )
            .await
            .json(),
            "invitations",
        ),
        pending_owner
    );
    // A member has no `users.manage`.
    assert_problem(
        &invite(&app, &recruiter_token, "x@example.com", "member", json!([])).await,
        403,
        "forbidden",
    );
    // A unit of another organization is not found for whoever may invite: a caller without
    // `users.manage` gets `403` before any lookup (ADR 0007 §1).
    for token in [&acme.owner_token] {
        assert_problem(
            &invite(
                &app,
                token,
                "x@example.com",
                "member",
                json!([{ "business_unit_id": other.unit, "role": "recruiter" }]),
            )
            .await,
            404,
            "not-found",
        );
    }
    // An address of an existing user, in any case, is a conflict.
    let taken = invite(
        &app,
        &acme.owner_token,
        " OWNER@example.com",
        "member",
        json!([]),
    )
    .await;
    assert_problem(&taken, 409, "conflict");
    assert!(!taken.text.contains(OWNER_EMAIL), "{}", taken.text);
    // The same address in another organization is fine: emails are unique per organization.
    assert_eq!(
        invite(
            &app,
            &other.owner_token,
            "rec@example.com",
            "member",
            json!([])
        )
        .await
        .status,
        201
    );

    assert_eq!(
        error_codes(&invite(&app, &acme.owner_token, "not an email", "member", json!([])).await),
        vec!["email.invalid"]
    );
    let member = |unit, role| json!([{ "business_unit_id": unit, "role": role }]);
    assert_eq!(
        error_codes(
            &invite(
                &app,
                &acme.owner_token,
                "y@example.com",
                "admin",
                member(acme.unit, "recruiter")
            )
            .await
        ),
        vec!["memberships.not_member"]
    );
    assert_eq!(
        error_codes(
            &invite(
                &app,
                &acme.owner_token,
                "y@example.com",
                "member",
                member(archived, "recruiter")
            )
            .await
        ),
        vec!["memberships.archived_unit"]
    );
    let twice = json!([
        { "business_unit_id": acme.unit, "role": "recruiter" },
        { "business_unit_id": acme.unit, "role": "interviewer" },
    ]);
    let duplicate = invite(&app, &acme.owner_token, "y@example.com", "member", twice).await;
    assert_eq!(error_codes(&duplicate), vec!["memberships.duplicate_unit"]);
    assert_eq!(
        duplicate.json()["errors"][0]["pointer"],
        "/memberships/1/business_unit_id"
    );
    let unknown_role = invite(
        &app,
        &acme.owner_token,
        "y@example.com",
        "superuser",
        json!([]),
    )
    .await;
    assert_problem(&unknown_role, 422, "validation-failed");

    // Only the three successful invitations sent email.
    assert_eq!(sender.sent().len(), 3);
    let list = common::call(
        &app.router,
        "GET",
        "/v1/invitations",
        &recruiter_token,
        None,
    )
    .await;
    assert_problem(&list, 403, "forbidden");
}

/// AC 6: in the Community build `client_reviewer` cannot be invited, assigned, or granted on
/// acceptance, while an external-client unit can still be marked as one.
#[tokio::test]
async fn client_reviewer_is_an_enterprise_feature_in_the_community_build() {
    let (app, sender) = recording_app().await;
    let acme = org(&app, "acme").await;
    let marked = common::call(
        &app.router,
        "PATCH",
        &format!("/v1/business-units/{}", acme.unit),
        &acme.owner_token,
        Some(json!({ "is_external_client": true })),
    )
    .await;
    assert_eq!(marked.status, 200, "{}", marked.text);
    assert_eq!(marked.json()["is_external_client"], true);

    let reviewer = json!([{ "business_unit_id": acme.unit, "role": "client_reviewer" }]);
    let invited = invite(
        &app,
        &acme.owner_token,
        "client@example.com",
        "member",
        reviewer.clone(),
    )
    .await;
    assert_problem(&invited, 403, "enterprise-feature");
    assert!(sender.sent().is_empty());
    assert!(testing::snapshot(&app.pool, "invitations").await.is_empty());

    let member = testing::insert_user(
        &app.pool,
        acme.id,
        "member@example.com",
        OrgRole::Member,
        None,
    )
    .await;
    let assigned = common::call(
        &app.router,
        "PUT",
        &format!("/v1/users/{member}/memberships"),
        &acme.owner_token,
        Some(reviewer),
    )
    .await;
    assert_problem(&assigned, 403, "enterprise-feature");
    assert!(
        testing::snapshot(&app.pool, "business_unit_memberships")
            .await
            .is_empty()
    );

    // A reviewer invitation issued before a switch to Community must stay unused (ADR 0003 A4).
    let (_, token) = testing::insert_invitation(
        &app.pool,
        acme.id,
        acme.owner,
        "client@example.com",
        OrgRole::Member,
        &[(acme.unit, BusinessUnitRole::ClientReviewer)],
        common::start_time(),
    )
    .await;
    let users = testing::snapshot(&app.pool, "users").await;
    let sessions = testing::snapshot(&app.pool, "sessions").await;
    let invitations = testing::snapshot(&app.pool, "invitations").await;
    let accepted = accept(&app, token.expose(), "Client", "client long password").await;
    assert_problem(&accepted, 403, "enterprise-feature");
    assert_eq!(testing::snapshot(&app.pool, "users").await, users);
    assert_eq!(testing::snapshot(&app.pool, "sessions").await, sessions);
    assert_eq!(
        testing::snapshot(&app.pool, "invitations").await,
        invitations
    );
    assert!(
        testing::snapshot(&app.pool, "business_unit_memberships")
            .await
            .is_empty()
    );
}

/// §7.5: acceptance validates the name and password and keeps the invitation usable when it
/// fails; an address taken since the invitation is a conflict.
#[tokio::test]
async fn a_failed_acceptance_changes_nothing_and_the_link_still_works() {
    let (app, sender) = recording_app().await;
    let acme = org(&app, "acme").await;
    invite(
        &app,
        &acme.owner_token,
        "ed@example.com",
        "member",
        json!([]),
    )
    .await;
    let token = recorded_token(&sender, ACCEPT_PATH);

    let short = accept(&app, &token, "Ed", "too short").await;
    assert_eq!(error_codes(&short), vec!["password.too_short"]);
    assert_eq!(short.json()["errors"][0]["pointer"], "/password");
    let as_email = accept(&app, &token, "", "ED@example.com").await;
    assert_eq!(
        error_codes(&as_email),
        vec!["display_name.invalid_length", "password.equals_email"]
    );
    assert_eq!(
        error_codes(&accept(&app, &token, "Ed", "  ED@example.com     ").await),
        vec!["password.equals_email"]
    );
    assert!(short.headers.get("set-cookie").is_none());
    assert_problem(
        &accept(&app, &"A".repeat(43), "Ed", PASSWORD).await,
        400,
        "invalid-token",
    );
    assert_problem(
        &accept(&app, "short", "Ed", PASSWORD).await,
        400,
        "invalid-token",
    );
    assert_problem(&lookup(&app, "").await, 400, "invalid-token");
    assert_eq!(lookup(&app, &token).await.status, 200);

    // The address joined the organization another way since: a conflict, and nothing changes.
    let user_rows = testing::snapshot(&app.pool, "users").await.len();
    testing::insert_user(&app.pool, acme.id, "ed@example.com", OrgRole::Member, None).await;
    let conflict = accept(&app, &token, "Ed", PASSWORD).await;
    assert_problem(&conflict, 409, "conflict");
    assert!(conflict.headers.get("set-cookie").is_none());
    assert_eq!(
        testing::snapshot(&app.pool, "users").await.len(),
        user_rows + 1
    );
    assert_eq!(lookup(&app, &token).await.status, 200, "still pending");
}

/// §7.5: an owner invitation makes an owner; a membership in a unit archived since the
/// invitation is left out.
#[tokio::test]
async fn acceptance_grants_the_role_and_the_memberships_still_possible() {
    let (app, sender) = recording_app().await;
    let acme = org(&app, "acme").await;
    invite(
        &app,
        &acme.owner_token,
        "co-owner@example.com",
        "owner",
        json!([]),
    )
    .await;
    let owner_token = recorded_token(&sender, ACCEPT_PATH);
    let second = testing::create_business_unit(&app.pool, acme.id, "Second").await;
    let memberships = json!([
        { "business_unit_id": acme.unit, "role": "interviewer" },
        { "business_unit_id": second, "role": "hiring_manager" },
    ]);
    invite(
        &app,
        &acme.owner_token,
        "member@example.com",
        "member",
        memberships,
    )
    .await;
    let member_token = recorded_token(&sender, ACCEPT_PATH);
    testing::set_business_unit_state(&app.pool, second, true, false).await;

    let owner = accept(&app, &owner_token, "Co Owner", PASSWORD)
        .await
        .json();
    assert_eq!(owner["user"]["org_role"], "owner");
    assert!(
        owner["permissions"]["organization"]
            .as_array()
            .unwrap()
            .contains(&json!("owners.manage"))
    );
    let member = accept(&app, &member_token, "Member", PASSWORD).await;
    assert_eq!(member.status, 200, "{}", member.text);
    let units = member.json()["business_units"].clone();
    assert_eq!(
        units,
        json!([{
            "id": acme.unit.to_string(),
            "name": "acme Inc.",
            "country_code": "BR",
            "currency_code": "BRL",
            "distance_unit": "km",
            "is_external_client": false,
            "archived": false,
            "role": "interviewer",
        }])
    );
}

/// The invitation routes need the email sender: without one, nothing is stored (`503`).
#[tokio::test]
async fn without_an_email_sender_no_invitation_is_stored() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let response = invite(
        &app,
        &acme.owner_token,
        "x@example.com",
        "member",
        json!([]),
    )
    .await;
    assert_problem(&response, 503, "service-unavailable");
    assert!(testing::snapshot(&app.pool, "invitations").await.is_empty());
}

/// A failing email service stores nothing either: the invitation exists exactly when its email
/// was accepted.
#[tokio::test]
async fn a_failed_send_stores_no_invitation() {
    let (app, sender) = recording_app().await;
    let acme = org(&app, "acme").await;
    sender.fail_next(ats_core::email::EmailError::Unavailable);
    let response = invite(
        &app,
        &acme.owner_token,
        "x@example.com",
        "member",
        json!([]),
    )
    .await;
    assert_problem(&response, 502, "upstream-failed");
    assert!(testing::snapshot(&app.pool, "invitations").await.is_empty());
}

fn post_without_origin(uri: &str, body: &Value, origin: Option<&str>) -> Request<Body> {
    let mut builder = Request::post(uri).header("content-type", "application/json");
    if let Some(origin) = origin {
        builder = builder.header("origin", origin);
    }
    common::from_peer(
        builder.body(Body::from(body.to_string())).unwrap(),
        common::PEER,
    )
}

/// AC 8: `accept` and `lookup` with a missing or foreign `Origin` are rejected before anything
/// happens: no user, no cookie, and the invitation still works.
#[tokio::test]
async fn accept_and_lookup_without_the_public_origin_are_csrf_rejected() {
    let (app, sender) = recording_app().await;
    let acme = org(&app, "acme").await;
    invite(
        &app,
        &acme.owner_token,
        "fay@example.com",
        "member",
        json!([]),
    )
    .await;
    let token = recorded_token(&sender, ACCEPT_PATH);
    let before = testing::tenant_digest(&app.pool).await;

    for origin in [None, Some("https://evil.example.com"), Some("null")] {
        for (uri, body) in [
            (
                "/v1/invitations/accept",
                json!({ "token": token, "display_name": "Fay", "password": PASSWORD }),
            ),
            ("/v1/invitations/lookup", json!({ "token": token })),
        ] {
            let response = common::send(&app.router, post_without_origin(uri, &body, origin)).await;
            assert_problem(&response, 403, "csrf-rejected");
            assert!(
                response.headers.get("set-cookie").is_none(),
                "{origin:?} {uri}"
            );
            assert!(
                !response.text.contains("fay@example.com"),
                "{}",
                response.text
            );
        }
    }
    assert_eq!(
        testing::tenant_digest(&app.pool).await,
        before,
        "nothing changed"
    );
    assert_eq!(lookup(&app, &token).await.status, 200);
    let accepted = common::send(
        &app.router,
        post_without_origin(
            "/v1/invitations/accept",
            &json!({ "token": token, "display_name": "Fay", "password": PASSWORD }),
            Some(ORIGIN),
        ),
    )
    .await;
    assert_eq!(
        accepted.status, 200,
        "the invitation still works: {}",
        accepted.text
    );
}

/// A malformed path ID names nothing.
#[tokio::test]
async fn a_malformed_invitation_id_is_not_found() {
    let (app, _) = recording_app().await;
    let acme = org(&app, "acme").await;
    for (method, uri) in [
        ("POST", "/v1/invitations/not-a-uuid/resend"),
        ("DELETE", "/v1/invitations/not-a-uuid"),
    ] {
        let response = common::call(&app.router, method, uri, &acme.owner_token, None).await;
        assert_problem(&response, 404, "not-found");
    }
}

#[test]
fn the_proxy_url_keeps_the_query_string_and_drops_the_server() {
    assert_eq!(
        common::team::through_url(
            "postgres://u:p@db.test:6432/app?host=/run/pg&application_name=ats&port=1",
            5000,
        ),
        "postgres://u:p@127.0.0.1:5000/app?application_name=ats"
    );
    assert_eq!(
        common::team::through_url("postgres://localhost/app?host=/run/pg", 5000),
        "postgres://127.0.0.1:5000/app"
    );
}

/// The body of a resend is optional, but one that is sent has to be JSON.
#[tokio::test]
async fn a_resend_with_a_body_that_is_not_json_is_malformed() {
    let (app, _) = recording_app().await;
    let acme = org(&app, "acme").await;
    let (mut parts, _) = common::session_request(
        "POST",
        &format!("/v1/invitations/{}/resend", uuid::Uuid::nil()),
        Some(&acme.owner_token),
        None,
    )
    .into_parts();
    parts
        .headers
        .insert("content-type", "application/json".parse().unwrap());
    let request = Request::from_parts(parts, Body::from("{"));
    let response = common::send(&app.router, request).await;
    assert_problem(&response, 400, "malformed-request");
}

// ---------------------------------------------------------------------------------------------
// A client that disconnects during the send (ADR 0007 §2, "An unknown outcome").

#[derive(Debug, Clone, Copy, PartialEq)]
enum Issuance {
    Creation,
    Replacement,
    Resend,
}

const ISSUANCES: [Issuance; 3] = [Issuance::Creation, Issuance::Replacement, Issuance::Resend];
const INVITEE: &str = "bo@example.com";

/// An application with a provider that holds sends, an admin who invites, and, unless the
/// issuance is a creation, the pending invitation it replaces or resends.
struct Dropped {
    app: AuthApp,
    mail: Arc<HoldingSender>,
    org: Org,
    admin: ats_core::ids::UserId,
    admin_token: String,
    previous: Option<(String, String)>,
}

impl Dropped {
    async fn new(issuance: Issuance) -> Self {
        let mail = HoldingSender::new();
        let app = AuthApp::with_email(mail.clone()).await;
        let org = org(&app, "acme").await;
        let admin = testing::insert_user(
            &app.pool,
            org.id,
            "admin@acme.example",
            OrgRole::Admin,
            None,
        )
        .await;
        let admin_token = common::session_for(&app.pool, org.id, admin).await;
        let previous = if issuance == Issuance::Creation {
            None
        } else {
            let invited = invite(&app, &org.owner_token, INVITEE, "member", json!([])).await;
            assert_eq!(invited.status, 201, "{}", invited.text);
            let id = invited.json()["id"].as_str().unwrap().to_owned();
            Some((id, mail.received()[0].token()))
        };
        // Late enough for the admin's next accepted request to record its activity.
        app.clock.advance(Duration::from_secs(3600));
        Self {
            app,
            mail,
            org,
            admin,
            admin_token,
            previous,
        }
    }

    fn request(&self, issuance: Issuance) -> Request<Body> {
        let (uri, body) = match (issuance, &self.previous) {
            (Issuance::Resend, Some((id, _))) => (format!("/v1/invitations/{id}/resend"), None),
            _ => (
                "/v1/invitations".to_owned(),
                Some(json!({ "email": INVITEE, "org_role": "member" })),
            ),
        };
        common::session_request("POST", &uri, Some(&self.admin_token), body.as_ref())
    }

    /// Sends the admin's request and drops it once the provider holds the email, as the server
    /// does when the client disconnects.
    async fn drop_during_send(&self, issuance: Issuance) -> HeldSend {
        let mut held = self.mail.hold_next();
        let router = self.app.router.clone();
        let request = self.request(issuance);
        let requested = tokio::spawn(async move { common::send(&router, request).await });
        held.held().await;
        requested.abort();
        assert!(requested.await.unwrap_err().is_cancelled());
        held
    }

    async fn admin_last_seen(&self) -> String {
        testing::snapshot(&self.app.pool, "sessions")
            .await
            .iter()
            .map(|row| serde_json::from_str::<Value>(row).unwrap())
            .find(|row| row["user_id"] == self.admin.to_string())
            .unwrap()["last_seen_at"]
            .to_string()
    }

    /// The link of the invitation before the dropped request still works.
    async fn assert_previous_link_works(&self) {
        if let Some((_, token)) = &self.previous {
            assert_eq!(lookup(&self.app, token).await.status, 200);
        }
    }
}

#[tokio::test]
async fn a_dropped_request_still_stores_the_invitation_whose_email_was_sent() {
    let logs = CapturedLogs::default();
    let _capture = logs.install();
    for issuance in ISSUANCES {
        let fx = Dropped::new(issuance).await;
        let seen_before = fx.admin_last_seen().await;
        let event = match issuance {
            Issuance::Resend => "team.invitation.resent",
            _ => "team.invitation.sent",
        };
        let events = || {
            let organization = format!("organization_id={}", fx.org.id);
            logs.contents()
                .lines()
                .filter(|line| {
                    line.contains(&format!("event=\"{event}\"")) && line.contains(&organization)
                })
                .count()
        };
        let events_before = events();

        let held = fx.drop_during_send(issuance).await;
        held.deliver();
        fx.app.background.idle().await;

        let token = fx.mail.received().last().unwrap().token();
        let preview = lookup(&fx.app, &token).await;
        assert_eq!(preview.status, 200, "{issuance:?}: {}", preview.text);
        if let Some((_, previous)) = &fx.previous {
            assert_problem(&lookup(&fx.app, previous).await, 400, "invalid-token");
        }
        assert_eq!(events() - events_before, 1, "{issuance:?}");
        assert_ne!(fx.admin_last_seen().await, seen_before, "{issuance:?}");
    }
}

#[tokio::test]
async fn a_dropped_request_whose_send_fails_stores_nothing() {
    for issuance in ISSUANCES {
        let fx = Dropped::new(issuance).await;
        let before = testing::snapshot(&fx.app.pool, "invitations").await;

        let held = fx.drop_during_send(issuance).await;
        held.fail();
        fx.app.background.idle().await;

        assert_eq!(
            testing::snapshot(&fx.app.pool, "invitations").await,
            before,
            "{issuance:?}"
        );
        fx.assert_previous_link_works().await;
    }
}

#[tokio::test]
async fn a_caller_who_loses_the_permission_after_dropping_the_request_stores_nothing() {
    for issuance in ISSUANCES {
        let fx = Dropped::new(issuance).await;
        let before = testing::snapshot(&fx.app.pool, "invitations").await;

        let held = fx.drop_during_send(issuance).await;
        let demoted = common::call(
            &fx.app.router,
            "PATCH",
            &format!("/v1/users/{}", fx.admin),
            &fx.org.owner_token,
            Some(json!({ "org_role": "member" })),
        )
        .await;
        assert_eq!(demoted.status, 200, "{}", demoted.text);
        held.deliver();
        fx.app.background.idle().await;

        assert_eq!(
            testing::snapshot(&fx.app.pool, "invitations").await,
            before,
            "{issuance:?}"
        );
        fx.assert_previous_link_works().await;
    }
}

/// A provider whose send panics.
struct PanickingSender;

impl EmailSender for PanickingSender {
    fn send(&self, _email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
        Box::pin(async { panic!("secret panic text") })
    }
}

#[tokio::test]
async fn a_panic_during_an_issuance_is_an_internal_error_without_the_panic_text() {
    let app = AuthApp::with_email(Arc::new(PanickingSender)).await;
    let acme = org(&app, "acme").await;
    let answered = invite(&app, &acme.owner_token, INVITEE, "member", json!([])).await;
    assert_problem(&answered, 500, "internal-error");
    assert!(!answered.text.contains("secret"), "{}", answered.text);
    app.background.idle().await;
    assert!(testing::snapshot(&app.pool, "invitations").await.is_empty());
}
