//! ATS-002 I1 criteria 4 and 6 (ADR 0010 section 1): a live candidate without an email is live.
//! Only `anonymized_at` says a candidate was erased, so the update, the portal overview, the
//! export, and the AI profile input all read such a candidate as themselves.

mod common;

use ats_core::ai::Clock;
use ats_core::country_packs::Purpose;
use ats_core::ids::CandidateId;
use ats_core::privacy::consents::ConsentAction;
use ats_core::privacy::guard::require_active_consent;
use ats_core::testing;
use ats_core::testing::ai_feature::append_consent;
use common::portal::{create_candidate, portal_call};
use common::team::{MailpitSender, org};
use common::{AuthApp, call};
use serde_json::{Value, json};

async fn phone_only_candidate(
    app: &AuthApp,
    token: &str,
    unit: ats_core::ids::BusinessUnitId,
) -> CandidateId {
    let created = create_candidate(
        app,
        token,
        unit,
        json!({
            "full_name": "Pia Phone",
            "phone": "+55 11 98765-4321",
            "linkedin_url": "https://www.linkedin.com/in/pia-phone",
            "country_code": "BR",
            "tax_id": { "kind": "cpf", "value": "390.533.447-05" },
        }),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    CandidateId::from_uuid(serde_json::from_value(created.json()["id"].clone()).unwrap())
}

#[tokio::test]
async fn a_live_candidate_without_an_email_reads_as_live_everywhere() {
    let app = AuthApp::with_email(MailpitSender::new()).await;
    let acme = org(&app, "acme").await;
    let id = phone_only_candidate(&app, &acme.owner_token, acme.unit).await;
    let path = format!("/v1/business-units/{}/candidates/{id}", acme.unit);

    // The staff update: it is not "anonymized", and a change applies.
    let updated = call(
        &app.router,
        "PATCH",
        &path,
        &acme.owner_token,
        Some(json!({ "full_name": "Pia Phone Souza" })),
    )
    .await;
    assert_eq!(updated.status, 200, "{}", updated.text);
    assert_eq!(updated.json()["email"], Value::Null);
    assert_eq!(updated.json()["anonymized_at"], Value::Null);

    // The portal overview of a session that proved the phone.
    let (_, token) = testing::insert_phone_portal_session(
        &app.pool,
        acme.id,
        acme.unit,
        id,
        "phone-session@ats.veytor.test",
        app.clock.now(),
    )
    .await;
    let cookie = token.cookie_value().to_owned();
    let me = portal_call(&app.router, "GET", "/v1/portal/me", &cookie, None).await;
    assert_eq!(me.status, 200, "{}", me.text);
    assert_eq!(me.json()["candidate"]["email"], Value::Null);
    assert_eq!(me.json()["candidate"]["full_name"], "Pia Phone Souza");

    // The candidate's own export: every key they hold, the tax ID as a kind only.
    let mut request = common::portal::unbound_portal_request(
        "GET",
        "/v1/portal/export",
        Some(&cookie),
        None,
        common::PEER,
    );
    request.headers_mut().insert(
        "talvoro-portal-session-reference",
        me.json()["session_reference"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap(),
    );
    let export = common::send(&app.router, request).await;
    assert_eq!(export.status, 200, "{}", export.text);
    let candidate = &export.json()["candidate"];
    assert_eq!(candidate["email"], Value::Null);
    assert_eq!(candidate["phone"], "+5511987654321");
    assert_eq!(
        candidate["linkedin_url"],
        "https://www.linkedin.com/in/pia-phone"
    );
    assert_eq!(
        candidate["tax_id"],
        json!({ "kind": "cpf", "on_file": true })
    );
    assert!(!export.text.contains("39053344705"), "{}", export.text);

    // The input an AI feature reads: the profile of a candidate with a consent.
    let now = app.clock.now();
    append_consent(
        &app.pool,
        acme.id,
        acme.unit,
        id,
        Purpose::AiScoring,
        ConsentAction::Granted,
        1,
        None,
        now,
    )
    .await;
    let mut tx = testing::tenant_tx(&app.pool, acme.id).await;
    let proof = require_active_consent(&mut tx, acme.unit, id, Purpose::AiScoring, now)
        .await
        .expect("a candidate without an email has a consent like any other");
    ats_core::privacy::ai_inputs::profile(&mut tx, &proof)
        .await
        .expect("a live candidate without an email is not anonymized");
}
