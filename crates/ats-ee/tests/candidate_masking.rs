//! ATS-002 S2 AC 5, consent and privacy spec §4 and §7.1, in the Enterprise build: on the
//! candidate list and the candidate read, a `client_reviewer` of an external-client unit sees
//! each candidate's full name shortened to the given name and the last name's initial, and
//! `email`, `phone`, `tax_id`, `linkedin_url` and `postal_code` as `null`, listed in `masked_fields`; owners, admins, recruiters, and
//! hiring managers of the same unit see every value with `masked_fields` empty. The unmasked
//! values appear in no response body the reviewer receives and in no log line.
//!
//! Alone in its binary: `tracing` caches each callsite's interest process-wide, so a capturing
//! subscriber must not race other tests. The test runs on one thread.
#![cfg(feature = "enterprise")]

mod common;

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::{Arc, Mutex};

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::candidates::identity::LookupQuery;
use ats_core::country_packs::CountryCode;
use ats_core::extensions::pii::{PiiField, PiiMasker, Viewer};
use ats_core::ids::CandidateId;
use ats_core::repo;
use ats_core::testing;
use ats_ee::pii::ExternalClientMasker;
use serde_json::{Value, json};

use common::{EnterpriseApp, Response};

/// Captures formatted log output.
#[derive(Clone, Default)]
struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl CapturedLogs {
    fn contents(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl Write for CapturedLogs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLogs {
    type Writer = CapturedLogs;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// The candidates: full name, the name a client reviewer sees, email, and phone.
const CANDIDATES: [(&str, &str, &str, Option<&str>); 3] = [
    (
        "Valentina Maria Bittencourt",
        "Valentina B.",
        "valentina.b@candidates.example",
        Some("+5511987650001"),
    ),
    (
        "Hamish Ogilvie",
        "Hamish O.",
        "hamish.o@candidates.example",
        Some("+447700900123"),
    ),
    // No phone: still masked, so the reviewer cannot tell whether one exists.
    ("Zuri", "Zuri", "zuri@candidates.example", None),
];

/// The pay staff record for every candidate: a value no reviewer may receive.
const PAY_CENTS: i64 = 7_654_321;

fn preferences() -> Value {
    json!({
        "desired_pay": { "min_cents": PAY_CENTS, "currency": "USD", "period": "month" },
        "contract_types": ["freelance"],
    })
}

/// The words a shortened name drops.
const DROPPED: [&str; 3] = ["Maria", "Bittencourt", "Ogilvie"];

fn items(response: &Response) -> Vec<Value> {
    assert_eq!(response.status, 200, "{}", response.text);
    response.json["items"].as_array().unwrap().clone()
}

#[tokio::test]
async fn a_client_reviewer_sees_shortened_names_and_no_contact_details() {
    let logs = CapturedLogs::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let app = EnterpriseApp::new().await;
    let unit = testing::create_business_unit(&app.pool, app.organization, "Client").await;
    testing::set_business_unit_state(&app.pool, unit, false, true).await;
    let (_, admin) = app.user("admin@staff.example", OrgRole::Admin).await;
    let mut members = Vec::new();
    for (email, role) in [
        ("recruiter@staff.example", BusinessUnitRole::Recruiter),
        ("hiring@staff.example", BusinessUnitRole::HiringManager),
        ("reviewer@client.example", BusinessUnitRole::ClientReviewer),
    ] {
        let (user, session) = app.user(email, OrgRole::Member).await;
        testing::insert_membership(&app.pool, app.organization, user, unit, role).await;
        members.push(session);
    }
    let [recruiter, hiring, reviewer] = <[String; 3]>::try_from(members).unwrap();

    // The recruiter creates the candidates; the creation response shows every value.
    let list = format!("/v1/business-units/{unit}/candidates");
    let mut ids = Vec::new();
    for (full_name, _, email, phone) in CANDIDATES {
        let created = app
            .send(
                "POST",
                &list,
                Some(&recruiter),
                json!({
                    "full_name": full_name, "email": email, "phone": phone,
                    "postal_code": "PSTL 12", "job_preferences": preferences(),
                }),
            )
            .await;
        assert_eq!(created.status, 201, "{}", created.text);
        assert_eq!(created.json["full_name"], full_name);
        assert_eq!(created.json["masked_fields"], json!([]));
        ids.push(created.json["id"].as_str().unwrap().to_owned());
    }

    app.background.idle().await;

    // The owner, the admin, the recruiter, and the hiring manager see every value.
    for session in [&app.owner_session, &admin, &recruiter, &hiring] {
        let listed = items(&app.send("GET", &list, Some(session), Value::Null).await);
        assert_eq!(listed.len(), CANDIDATES.len());
        for (id, (full_name, _, email, phone)) in ids.iter().zip(CANDIDATES) {
            let candidate = listed.iter().find(|c| c["id"] == id.as_str()).unwrap();
            assert_eq!(candidate["full_name"], full_name, "{candidate}");
            assert_eq!(candidate["email"], email, "{candidate}");
            assert_eq!(candidate["phone"], json!(phone), "{candidate}");
            assert_eq!(candidate["job_preferences"], preferences(), "{candidate}");
            assert_eq!(candidate["masked_fields"], json!([]), "{candidate}");
            let read = app
                .send("GET", &format!("{list}/{id}"), Some(session), Value::Null)
                .await;
            assert_eq!(&read.json, candidate, "{}", read.text);
        }
    }

    // The client reviewer sees the shortened names, no email, no phone, and `masked_fields`.
    let mut reviewer_bodies = Vec::new();
    let response = app.send("GET", &list, Some(&reviewer), Value::Null).await;
    let listed = items(&response);
    reviewer_bodies.push(response.text.clone());
    for (id, (_, shortened, _, _)) in ids.iter().zip(CANDIDATES) {
        let candidate = listed.iter().find(|c| c["id"] == id.as_str()).unwrap();
        let read = app
            .send("GET", &format!("{list}/{id}"), Some(&reviewer), Value::Null)
            .await;
        assert_eq!(read.status, 200, "{}", read.text);
        assert_eq!(&read.json, candidate, "{}", read.text);
        reviewer_bodies.push(read.text);
        assert_eq!(candidate["full_name"], shortened, "{candidate}");
        assert_eq!(candidate["email"], Value::Null, "{candidate}");
        assert_eq!(candidate["phone"], Value::Null, "{candidate}");
        assert_eq!(candidate["postal_code"], Value::Null, "{candidate}");
        assert_eq!(candidate["job_preferences"], Value::Null, "{candidate}");
        assert_eq!(
            candidate["masked_fields"],
            json!([
                "email",
                "phone",
                "tax_id",
                "linkedin_url",
                "postal_code",
                "job_preferences"
            ]),
            "{candidate}"
        );
    }

    // The MCP dossier tool answers each of them as REST does, and records the read.
    for (session, desired, masked) in [
        (&recruiter, preferences(), false),
        (&reviewer, Value::Null, true),
    ] {
        let call = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {
                "name": "ats_get_candidate_dossier",
                "arguments": { "business_unit_id": unit.to_string(), "candidate_id": ids[1] },
            },
        });
        let response = app.send("POST", "/mcp", Some(session), call).await;
        let candidate = &response.json["result"]["structuredContent"]["candidate"];
        assert_eq!(candidate["id"], ids[1].as_str(), "{}", response.text);
        assert_eq!(candidate["job_preferences"], desired, "{candidate}");
        let listed = candidate["masked_fields"].as_array().unwrap();
        assert_eq!(
            listed.contains(&json!("job_preferences")),
            masked,
            "{candidate}"
        );
        if masked {
            reviewer_bodies.push(response.text);
        }
    }
    let reads = testing::snapshot(&app.pool, "audit_logs").await;
    let reads = reads
        .iter()
        .filter(|row| row.contains("\"candidate.dossier_read\""));
    assert_eq!(reads.count(), 2);

    // An anonymized candidate: every PII field `null` for everyone, the same masked fields for
    // the reviewer.
    testing::anonymize_candidate(
        &app.pool,
        CandidateId::from_uuid(ids[0].parse().unwrap()),
        common::now(),
    )
    .await;
    let anonymized = format!("{list}/{}", ids[0]);
    let seen_by_reviewer = app
        .send("GET", &anonymized, Some(&reviewer), Value::Null)
        .await;
    assert_eq!(seen_by_reviewer.json["full_name"], Value::Null);
    assert_eq!(
        seen_by_reviewer.json["masked_fields"],
        json!([
            "email",
            "phone",
            "tax_id",
            "linkedin_url",
            "postal_code",
            "job_preferences"
        ])
    );
    let seen_by_owner = app
        .send("GET", &anonymized, Some(&app.owner_session), Value::Null)
        .await;
    assert_eq!(seen_by_owner.json["email"], Value::Null);
    assert_eq!(seen_by_owner.json["masked_fields"], json!([]));

    // The reviewer cannot change a candidate either.
    let refused = app
        .send(
            "PATCH",
            &format!("{list}/{}", ids[1]),
            Some(&reviewer),
            json!({ "full_name": "Changed" }),
        )
        .await;
    common::assert_problem(&refused, 403, "forbidden");
    reviewer_bodies.push(refused.text);

    for body in &reviewer_bodies {
        assert!(!body.contains("PSTL 12"), "{body}");
        assert!(!body.contains(&PAY_CENTS.to_string()), "{body}");
        assert!(!body.contains("freelance"), "{body}");
        for (_, _, email, phone) in CANDIDATES {
            assert!(!body.contains(email), "{body}");
            if let Some(phone) = phone {
                assert!(!body.contains(phone.trim_start_matches('+')), "{body}");
            }
        }
        assert!(!body.contains("@candidates.example"), "{body}");
        for dropped in DROPPED {
            assert!(!body.contains(dropped), "{body}");
        }
    }

    // ATS-007 spec §9 S1 item 7: the key lookup refuses the reviewer, and the exact lookup
    // by key, run with what the reviewer sees, matches none of the keys masked for them.
    let refused = app
        .send(
            "POST",
            &format!("/v1/business-units/{unit}/talent-pool/lookup"),
            Some(&reviewer),
            json!({ "key": CANDIDATES[1].2 }),
        )
        .await;
    common::assert_problem(&refused, 403, "forbidden");

    let linkedin = "https://www.linkedin.com/in/jane-doe";
    // A tax ID is read in the unit's country.
    let tax_id = "529.982.247-25";
    let digest = LookupQuery::parse(
        tax_id,
        CountryCode::parse("BR").unwrap(),
        app.organization,
        &testing::digest_keys(),
    )
    .tax_id_digests[0];
    let mut tx = app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE candidates SET linkedin_url = $2, tax_id_kind = 'cpf', tax_id_digest = $3
         WHERE id = $1",
    )
    .bind(ids[1].parse::<uuid::Uuid>().unwrap())
    .bind(linkedin)
    .bind(digest.as_bytes())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    for (role, found) in [
        (BusinessUnitRole::Recruiter, 1),
        (BusinessUnitRole::ClientReviewer, 0),
    ] {
        let roles = BTreeMap::from([(unit, role)]);
        for (key, country, field) in [
            (CANDIDATES[1].2, "GB", PiiField::Email),
            ("+447700900123", "GB", PiiField::Phone),
            (linkedin, "GB", PiiField::ProfileUrl),
            (tax_id, "BR", PiiField::PersonalTaxId),
        ] {
            let query = LookupQuery::parse(
                key,
                CountryCode::parse(country).unwrap(),
                app.organization,
                &testing::digest_keys(),
            );
            let mut tx = testing::tenant_tx(&app.pool, app.organization).await;
            let holders = repo::candidates::lookup_by_key(&mut tx, unit, &query, |_| {
                ExternalClientMasker.reveals(Viewer::new(&roles), unit, &[field])
            })
            .await
            .unwrap();
            tx.commit().await.unwrap();
            assert_eq!(holders.len(), found, "{role:?} {field:?}");
        }
    }

    // No log line of the whole test carries a name, an email, a phone, or a pay.
    let logs = logs.contents();
    assert!(!logs.contains(&PAY_CENTS.to_string()), "{logs}");
    assert!(
        logs.contains("candidate created"),
        "the subscriber captured the requests: {logs}"
    );
    for (full_name, _, email, phone) in CANDIDATES {
        for word in full_name.split_whitespace() {
            assert!(!logs.contains(word), "{word}: {logs}");
        }
        assert!(!logs.contains(email), "{logs}");
        if let Some(phone) = phone {
            assert!(!logs.contains(phone.trim_start_matches('+')), "{logs}");
        }
    }
    app.pool.close().await;
}
