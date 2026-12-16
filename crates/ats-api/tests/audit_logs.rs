//! ATS-002 S3 AC 7: the compliance audit trail (consent and privacy spec §7.7).
//!
//! Every action of §7.7 that this slice performs (`candidate.created`, `candidate.updated`,
//! `portal.link_sent`, `portal.signed_in`, `consent.granted`, `consent.withdrawn`) writes one
//! `audit_logs` row of IDs and closed-set values, and `GET /v1/audit-logs` lists the
//! organization's rows newest first, filtered and paginated, for callers with `privacy.read`.

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use ats_core::auth::OrgRole;
use ats_core::email::RecordingEmailSender;
use common::AuthApp;
use common::portal::{create_candidate, open_path, portal_call, redeem, request_link};
use common::team::{Org, assert_problem, org, recorded_token};
use serde_json::{Value, json};

async fn trail(app: &AuthApp, token: &str, query: &str) -> common::TestResponse {
    common::call(
        &app.router,
        "GET",
        &format!("/v1/audit-logs{query}"),
        token,
        None,
    )
    .await
}

/// Runs every action of the slice for one candidate of `acme`, one second apart. Returns the
/// candidate's ID.
async fn act(app: &AuthApp, sender: &RecordingEmailSender, acme: &Org) -> String {
    let tick = || app.clock.advance(Duration::from_secs(1));
    let email = format!("trail-{}@example.com", uuid::Uuid::new_v4().simple());
    // One phone per candidate: a phone is unique in its business unit.
    let phone = format!("+55119{:08}", uuid::Uuid::new_v4().as_u128() % 100_000_000);
    let created = create_candidate(
        app,
        &acme.owner_token,
        acme.unit,
        json!({ "full_name": "Ana Souza", "email": email }),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let id = created.json()["id"].as_str().unwrap().to_owned();
    tick();
    let updated = common::call(
        &app.router,
        "PATCH",
        &format!("/v1/business-units/{}/candidates/{id}", acme.unit),
        &acme.owner_token,
        Some(json!({ "full_name": "Ana Souza Lima", "phone": phone })),
    )
    .await;
    assert_eq!(updated.status, 200, "{}", updated.text);
    app.background.idle().await;
    tick();
    let link = request_link(app, &acme.slug, &email, "198.51.100.7").await;
    assert_eq!(link.status, 202);
    tick();
    let opened = redeem(&app.router, &recorded_token(sender, &open_path(&acme.slug))).await;
    assert_eq!(opened.status, 200, "{}", opened.text);
    let cookie = opened.portal_cookie();
    let notice = opened.json()["notices"]["ai_scoring"].clone();
    for action in ["grant", "withdraw"] {
        tick();
        let decided = portal_call(
            &app.router,
            "PUT",
            "/v1/portal/consents/ai_scoring",
            &cookie,
            Some(json!({
                "action": action,
                "notice_version": notice["version"],
                "notice_sha256": notice["sha256"],
            })),
        )
        .await;
        assert_eq!(decided.status, 200, "{}", decided.text);
    }
    id
}

#[tokio::test]
async fn every_action_of_the_slice_writes_one_row_listed_newest_first() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let id = act(&app, &sender, &acme).await;

    let response = trail(&app, &acme.owner_token, "").await;
    assert_eq!(response.status, 200, "{}", response.text);
    let body = response.json();
    assert_eq!(body["next_cursor"], Value::Null);
    let items = body["items"].as_array().unwrap();
    let actions: Vec<&str> = items
        .iter()
        .map(|item| item["action"].as_str().unwrap())
        .collect();
    // Newest first. Creating a candidate and emailing its privacy notice happen at the same
    // time, so the order of those two follows their IDs.
    assert_eq!(
        actions[..4],
        [
            "consent.withdrawn",
            "consent.granted",
            "portal.signed_in",
            "portal.link_sent",
        ]
    );
    // The update changed fields, added a phone, and emailed the holder at the same clock instant.
    let mut update_rows = actions[4..7].to_vec();
    update_rows.sort_unstable();
    assert_eq!(
        update_rows,
        [
            "candidate.contact_key_changed",
            "candidate.updated",
            "key_notice.sent"
        ]
    );
    let mut oldest = actions[7..].to_vec();
    oldest.sort_unstable();
    assert_eq!(
        oldest,
        [
            "candidate.contact_key_changed",
            "candidate.created",
            "portal.link_sent",
            "privacy_notice.sent"
        ]
    );
    let times: Vec<&str> = items
        .iter()
        .map(|item| item["occurred_at"].as_str().unwrap())
        .collect();
    assert!(times.windows(2).all(|pair| pair[0] >= pair[1]), "{times:?}");
    for item in items {
        assert_eq!(
            item["subject"],
            json!({ "kind": "candidate", "id": id }),
            "{item}"
        );
        assert_eq!(item["business_unit_id"], acme.unit.to_string(), "{item}");
    }

    let by_action = |action: &str| {
        items
            .iter()
            .find(|item| item["action"] == action)
            .unwrap()
            .clone()
    };
    assert_eq!(
        by_action("candidate.created")["actor"],
        json!({ "kind": "user", "id": acme.owner.to_string() })
    );
    assert_eq!(
        by_action("candidate.updated")["details"],
        json!({ "fields": ["full_name", "phone"] })
    );
    assert_eq!(by_action("candidate.created")["details"], json!({}));
    assert_eq!(
        by_action("key_notice.sent")["details"],
        json!({ "key": "phone", "channel": "email" })
    );
    let reasons: BTreeSet<&str> = items
        .iter()
        .filter(|item| item["action"] == "portal.link_sent")
        .map(|item| item["details"]["reason"].as_str().unwrap())
        .collect();
    assert_eq!(reasons.len(), 2, "{reasons:?}");
    assert!(reasons.contains("privacy_notice"), "{reasons:?}");
    let signed_in = by_action("portal.signed_in");
    assert_eq!(signed_in["actor"], json!({ "kind": "candidate", "id": id }));
    let session = signed_in["details"]["portal_session_id"].clone();
    for action in ["consent.granted", "consent.withdrawn"] {
        let item = by_action(action);
        assert_eq!(item["actor"], json!({ "kind": "candidate", "id": id }));
        assert_eq!(item["details"]["purpose"], "ai_scoring");
        assert_eq!(item["details"]["portal_session_id"], session);
        assert!(item["details"]["consent_id"].is_string());
        assert!(item["details"]["notice_version"].is_u64());
    }
    // A staff request records its request ID as the trace.
    assert!(
        uuid::Uuid::try_parse(by_action("candidate.created")["trace_id"].as_str().unwrap()).is_ok()
    );
}

#[tokio::test]
async fn the_trail_filters_and_pages() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let first = act(&app, &sender, &acme).await;
    let second = act(&app, &sender, &acme).await;

    let ids = |response: &common::TestResponse| -> Vec<String> {
        assert_eq!(response.status, 200, "{}", response.text);
        response.json()["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let all = ids(&trail(&app, &acme.owner_token, "").await);
    // Per candidate: created, two contact key changes (email, phone), updated, two links, the
    // privacy notice sent, the key change notice sent, signed in, granted, withdrawn.
    assert_eq!(all.len(), 22);

    let about_first = trail(
        &app,
        &acme.owner_token,
        &format!("?subject_kind=candidate&subject_id={first}"),
    )
    .await;
    assert_eq!(ids(&about_first).len(), 11);
    assert!(
        about_first.json()["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["subject"]["id"] == first.as_str())
    );
    let other_kind = trail(
        &app,
        &acme.owner_token,
        &format!("?subject_kind=user&subject_id={second}"),
    )
    .await;
    assert!(ids(&other_kind).is_empty());
    let granted = trail(&app, &acme.owner_token, "?action=consent.granted").await;
    assert_eq!(ids(&granted).len(), 2);

    // Pages of 3 return every row once, in the same order.
    let mut paged = Vec::new();
    let mut query = "?limit=3".to_owned();
    loop {
        let page = trail(&app, &acme.owner_token, &query).await;
        let page_ids = ids(&page);
        assert!(page_ids.len() <= 3);
        paged.extend(page_ids);
        match page.json()["next_cursor"].as_str() {
            Some(cursor) => query = format!("?limit=3&cursor={cursor}"),
            None => break,
        }
    }
    assert_eq!(paged, all);

    for query in [
        "?limit=0",
        "?limit=101",
        "?action=candidate.deleted",
        "?cursor=not-a-cursor",
        "?subject_id=not-a-uuid",
    ] {
        let response = trail(&app, &acme.owner_token, query).await;
        assert_problem(&response, 400, "malformed-request");
    }
}

#[tokio::test]
async fn only_privacy_read_opens_the_trail() {
    let app = AuthApp::with_email(Arc::new(RecordingEmailSender::new())).await;
    let acme = org(&app, "acme").await;
    for (role, status) in [
        (OrgRole::Owner, 200),
        (OrgRole::Admin, 200),
        (OrgRole::Member, 403),
    ] {
        let user = ats_core::testing::insert_user(
            &app.pool,
            acme.id,
            &format!("{role:?}-{}@example.com", uuid::Uuid::new_v4().simple()).to_lowercase(),
            role,
            None,
        )
        .await;
        let token = common::session_for(&app.pool, acme.id, user).await;
        let response = trail(&app, &token, "").await;
        assert_eq!(response.status, status, "{role:?}: {}", response.text);
    }
    let anonymous = common::send(
        &app.router,
        common::session_request("GET", "/v1/audit-logs", None, None),
    )
    .await;
    assert_problem(&anonymous, 401, "unauthenticated");
}
