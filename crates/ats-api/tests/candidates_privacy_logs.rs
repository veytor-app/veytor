//! ATS-002 S2 AC 6, REL-08: the logs of every candidate path (create, list, read, update, and
//! their `403`, `404`, `409`, `410`, and `422` answers) carry their events with IDs, and never a
//! candidate's name, email, or phone (consent and privacy spec §4).
//!
//! Every PII value is a unique canary, including the invalid values a `422` refuses and the
//! email a `409` refuses. Alone in its binary: `tracing` caches each callsite's interest
//! process-wide, so a capturing subscriber must not race other tests. The test runs on one
//! thread.

mod common;

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::ids::CandidateId;
use ats_core::testing;
use serde_json::{Value, json};

use common::{AuthApp, CapturedLogs, call};

const NAME: &str = "Quintessa Canaryname";
const NEW_NAME: &str = "Quillon Canaryrenamed";
const EMAIL: &str = "quintessa.canary@example.org";
const NEW_EMAIL: &str = "quillon.canary@example.org";
const PHONE: &str = "+15550001234";
const NEW_PHONE: &str = "+5511900004321";
const BAD_EMAIL: &str = "canary-not-an-address";
const BAD_PHONE: &str = "0099887766";
const BAD_NAME: &str = "Canary\u{7}Control";
// ATS-002 I1 (ADR 0010 section 2): the profile URL and the tax ID are keys too.
const LINKEDIN: &str = "https://www.linkedin.com/in/quintessa-canary-profile";
const NEW_LINKEDIN: &str = "https://www.linkedin.com/in/quillon-canary-renamed";
const BAD_LINKEDIN: &str = "https://example.org/in/canary-not-a-profile";
const TAX_ID: &str = "390.533.447-05";
const BAD_TAX_ID: &str = "390.533.447-99";

const CANARIES: [&str; 18] = [
    "Quintessa",
    "Canaryname",
    "Quillon",
    "Canaryrenamed",
    EMAIL,
    NEW_EMAIL,
    "15550001234",
    "5511900004321",
    BAD_EMAIL,
    BAD_PHONE,
    "Canary\u{7}Control",
    "quintessa-canary-profile",
    "quillon-canary-renamed",
    "canary-not-a-profile",
    "39053344705",
    TAX_ID,
    BAD_TAX_ID,
    "390.533.447",
];

#[tokio::test]
async fn candidate_logs_carry_ids_and_no_personal_data() {
    let logs = CapturedLogs::default();
    let guard = logs.install();
    let app = AuthApp::new().await;
    let (organization, unit) = testing::create_organization(&app.pool, "privacy-candidates").await;
    let owner = testing::insert_user(
        &app.pool,
        organization,
        "owner@example.com",
        OrgRole::Owner,
        None,
    )
    .await;
    let owner = common::session_for(&app.pool, organization, owner).await;
    let interviewer = testing::insert_user(
        &app.pool,
        organization,
        "interviewer@example.com",
        OrgRole::Member,
        None,
    )
    .await;
    testing::insert_membership(
        &app.pool,
        organization,
        interviewer,
        unit,
        BusinessUnitRole::Interviewer,
    )
    .await;
    let interviewer = common::session_for(&app.pool, organization, interviewer).await;
    let list = format!("/v1/business-units/{unit}/candidates");
    let send = |token: &str, method: &str, uri: &str, body: Option<Value>| {
        let router = app.router.clone();
        let token = token.to_owned();
        let method = method.to_owned();
        let uri = uri.to_owned();
        async move { call(&router, &method, &uri, &token, body).await }
    };

    let created = send(
        &owner,
        "POST",
        &list,
        Some(json!({
            "full_name": NAME,
            "email": EMAIL,
            "phone": PHONE,
            "linkedin_url": LINKEDIN,
            "country_code": "BR",
            "tax_id": { "kind": "cpf", "value": TAX_ID },
        })),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let id = created.json()["id"].as_str().unwrap().to_owned();
    let one = format!("{list}/{id}");

    let answers = [
        // 409: the same email again.
        send(
            &owner,
            "POST",
            &list,
            Some(json!({
                "full_name": NAME,
                "email": EMAIL,
                "linkedin_url": LINKEDIN,
                "country_code": "BR",
                "tax_id": { "kind": "cpf", "value": TAX_ID },
            })),
        )
        .await
        .status,
        // 422: every field invalid.
        send(
            &owner,
            "POST",
            &list,
            Some(json!({
                "full_name": BAD_NAME,
                "email": BAD_EMAIL,
                "phone": BAD_PHONE,
                "linkedin_url": BAD_LINKEDIN,
                "country_code": "BR",
                "tax_id": { "kind": "cpf", "value": BAD_TAX_ID },
            })),
        )
        .await
        .status,
        send(&owner, "GET", &list, None).await.status,
        send(&owner, "GET", &one, None).await.status,
        send(
            &owner,
            "PATCH",
            &one,
            Some(json!({
                "full_name": NEW_NAME,
                "email": NEW_EMAIL,
                "phone": NEW_PHONE,
                "linkedin_url": NEW_LINKEDIN,
            })),
        )
        .await
        .status,
        send(
            &owner,
            "PATCH",
            &one,
            Some(json!({ "email": BAD_EMAIL, "phone": BAD_PHONE, "linkedin_url": BAD_LINKEDIN })),
        )
        .await
        .status,
        // 403: a role without the candidate permissions.
        send(&interviewer, "GET", &one, None).await.status,
        send(
            &interviewer,
            "POST",
            &list,
            Some(json!({ "full_name": NAME, "email": "other@example.org" })),
        )
        .await
        .status,
        // 404: an unknown candidate.
        send(
            &owner,
            "PATCH",
            &format!("{list}/{}", uuid::Uuid::new_v4()),
            Some(json!({ "full_name": NAME })),
        )
        .await
        .status,
    ];
    assert_eq!(answers, [409, 422, 200, 200, 200, 422, 403, 403, 404]);

    // 410: an anonymized candidate.
    testing::anonymize_candidate(
        &app.pool,
        CandidateId::from_uuid(id.parse().unwrap()),
        common::start_time(),
    )
    .await;
    let gone = send(
        &owner,
        "PATCH",
        &one,
        Some(json!({ "full_name": NAME, "email": EMAIL })),
    )
    .await;
    assert_eq!(gone.status, 410, "{}", gone.text);
    drop(guard);

    let logs = logs.contents();
    assert!(
        logs.contains("candidate created") && logs.contains("candidate updated"),
        "the subscriber captured the candidate events: {logs}"
    );
    assert!(logs.contains(&id), "events carry the candidate ID: {logs}");
    for canary in CANARIES {
        assert!(!logs.contains(canary), "{canary} in the logs:\n{logs}");
    }
    app.pool.close().await;
}
