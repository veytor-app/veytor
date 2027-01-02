mod common;

#[tokio::test]
async fn default_enterprise_interviewer_is_disabled() {
    let app = common::EnterpriseApp::new().await;
    let digest = ats_core::testing::TenantDigest::for_tables(
        [
            "interviews",
            "interview_attempts",
            "interview_turns",
            "privacy_consents",
            "audit_logs",
            "ai_scoring_audit_logs",
        ]
        .map(str::to_owned)
        .to_vec(),
    );
    let before = digest.read(&app.pool).await;
    let jobs =
        ats_core::testing::system_scalar(&app.pool, "SELECT count(*)::text FROM underway.task")
            .await;
    let id = uuid::Uuid::new_v4();
    let unit = app.unit;
    let room = "/v1/interview-room";
    for (method, path) in [
        ("GET", room.to_owned()),
        ("POST", format!("{room}/consent")),
        ("POST", format!("{room}/opt-out")),
        ("POST", format!("{room}/attempts")),
        ("POST", format!("{room}/attempts/{id}/answers")),
        ("POST", format!("{room}/attempts/{id}/end")),
        ("PUT", format!("{room}/attempts/{id}/recording")),
        (
            "POST",
            format!("/v1/business-units/{unit}/applications/{id}/recorded-interviews/ai"),
        ),
        (
            "POST",
            format!("/v1/business-units/{unit}/recorded-interviews/{id}/resend"),
        ),
        (
            "POST",
            format!("/v1/business-units/{unit}/recorded-interviews/{id}/cancel"),
        ),
        (
            "GET",
            format!("/v1/business-units/{unit}/recorded-interviews/{id}/attempts"),
        ),
    ] {
        let session = path
            .starts_with("/v1/business-units/")
            .then_some(app.owner_session.as_str());
        let response = app
            .send(method, &path, session, serde_json::Value::Null)
            .await;
        common::assert_problem(&response, 403, "enterprise-feature");
    }
    assert_eq!(digest.read(&app.pool).await, before);
    assert_eq!(
        ats_core::testing::system_scalar(&app.pool, "SELECT count(*)::text FROM underway.task")
            .await,
        jobs
    );
}

use ats_core::{
    extensions::interviewer::Error,
    ids::{ApplicationId, InterviewId},
    testing::{self, pipeline},
};
use ats_ee::interviewer::{RoomKey, authenticate};
use uuid::Uuid;

async fn invitation(app: &common::EnterpriseApp) -> (InterviewId, ApplicationId) {
    invitation_for(app, "candidate@example.test").await
}

async fn invitation_for(app: &common::EnterpriseApp, email: &str) -> (InterviewId, ApplicationId) {
    let candidate = testing::insert_candidate(
        &app.pool,
        app.organization,
        app.unit,
        app.owner,
        "Candidate",
        email,
        common::now(),
    )
    .await;
    let fixture = pipeline::insert_application(
        &app.pool,
        app.organization,
        app.unit,
        candidate,
        app.owner,
        common::now(),
    )
    .await;
    let id = InterviewId::new();
    let (org, unit, owner) = (app.organization, app.unit, app.owner);
    let (job, application, stage_id) = (
        fixture.job_id,
        fixture.application_id,
        fixture.interview_stage_id,
    );
    let mut tx = testing::tenant_tx(&app.pool, app.organization).await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "INSERT INTO interviews
        (id, organization_id, business_unit_id, job_id, application_id, candidate_id,
         stage_id, kind, status, locale, created_by, question_count, created_at, expires_at)
        VALUES ('{id}','{org}','{unit}','{job}','{application}','{candidate}','{stage_id}',
                'ai_autonomous_voice','invited','en-US','{owner}',5,
                clock_timestamp(),clock_timestamp() + interval '7 days')"
        ),
    )
    .await;
    tx.commit().await.unwrap();
    (id, ApplicationId::from_uuid(fixture.application_id))
}

#[tokio::test]
async fn room_link_binds_the_organization_and_version() {
    let app = common::EnterpriseApp::new().await;
    let (id, _) = invitation(&app).await;
    let key = RoomKey::new([7; 32]);
    let token = key.token(app.organization, id, 1);
    let link = authenticate(&app.pool, &key, &token).await.unwrap();
    assert_eq!(link.interview_id(), id);
    let other = ats_core::ids::OrganizationId::from_uuid(Uuid::new_v4());
    for invalid in [
        String::new(),
        format!("Bearer {token}"),
        format!("{token}="),
        key.token(other, id, 1),
        key.token(app.organization, id, 2),
        key.token(app.organization, InterviewId::new(), 1),
        RoomKey::new([8; 32]).token(app.organization, id, 1),
    ] {
        assert!(matches!(
            authenticate(&app.pool, &key, &invalid).await,
            Err(Error::InvalidToken)
        ));
    }
}

#[tokio::test]
async fn room_rechecks_a_verified_link_under_locks() {
    let app = common::EnterpriseApp::new().await;
    let (id, application) = invitation(&app).await;
    let key = RoomKey::new([7; 32]);
    let auth = key.token(app.organization, id, 1);
    let link = authenticate(&app.pool, &key, &auth).await.unwrap();
    let room = link.lock(&app.pool, None).await.unwrap();
    assert_eq!(room.application_id(), application);
    assert!(matches!(
        room.require_consent(),
        Err(Error::ConsentRequired)
    ));
    room.commit().await.unwrap();

    let org = app.organization;
    let mut tx = testing::tenant_tx(&app.pool, app.organization).await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE interviews SET link_version = 2 WHERE organization_id = '{org}' AND id = '{id}'"
        ),
    )
    .await;
    tx.commit().await.unwrap();
    assert!(matches!(
        link.lock(&app.pool, None).await,
        Err(Error::InvalidToken)
    ));
    assert!(matches!(
        authenticate(&app.pool, &key, &auth).await,
        Err(Error::InvalidToken)
    ));
}

#[tokio::test]
async fn room_contact_correction_invalidates_the_link_even_after_restoration() {
    let app = common::EnterpriseApp::new().await;
    let (id, _) = invitation(&app).await;
    let key = RoomKey::new([7; 32]);
    let auth = key.token(app.organization, id, 1);
    let link = authenticate(&app.pool, &key, &auth).await.unwrap();
    let (org, unit) = (app.organization, app.unit);
    let attempt = Uuid::new_v4();
    let recording = format!(
        "orgs/{}/interviews/{id}/attempts/{attempt}/recordings/{}",
        app.organization,
        Uuid::new_v4()
    );
    let mut tx = testing::tenant_tx(&app.pool, app.organization).await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "INSERT INTO interview_attempts
        (id, organization_id, business_unit_id, interview_id, mode, number, status, started_at,
         deadline_at, recording_object_key, recording_size_bytes, plan)
        VALUES ('{attempt}','{org}','{unit}','{id}','official',1,'in_progress',clock_timestamp(),
                clock_timestamp() + interval '1 minute','{recording}',1,'[]')"
        ),
    )
    .await;
    testing::execute_plain(&mut tx, &format!("INSERT INTO interview_turns
        (id, organization_id, business_unit_id, attempt_id, seq, kind, question_id, text,
         start_ms, end_ms, created_at)
        VALUES (gen_random_uuid(),'{org}','{unit}','{attempt}',1,'question','1','Question',0,1,clock_timestamp())")).await;
    tx.commit().await.unwrap();

    let digest = testing::TenantDigest::interview_decisions();
    let before = digest.read(&app.pool).await;
    for address in ["other@example.test", "candidate@example.test"] {
        let mut tx = testing::tenant_tx(&app.pool, app.organization).await;
        let candidate = ats_core::repo::candidates::get(&mut tx, app.unit, link.candidate_id())
            .await
            .unwrap()
            .unwrap();
        let mut fields = candidate.fields().unwrap();
        fields.email = Some(address.to_owned());
        ats_core::repo::candidates::update_dated(
            &mut tx,
            &testing::digest_keys(),
            app.unit,
            candidate.id,
            &fields,
            None,
            common::now(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert!(matches!(
            link.lock(&app.pool, None).await,
            Err(Error::InvalidToken)
        ));
    }
    assert_eq!(digest.read(&app.pool).await, before);
    let state = testing::system_scalar(&app.pool, &format!("SELECT concat_ws('|', i.status, i.link_version, a.status, a.plan IS NULL AND a.recording_object_key IS NULL,
            NOT EXISTS (SELECT 1 FROM interview_turns WHERE organization_id = '{org}' AND attempt_id = a.id),
            EXISTS (SELECT 1 FROM object_deletions WHERE organization_id = '{org}' AND object_key = '{recording}'))
         FROM interviews i JOIN interview_attempts a ON a.organization_id = i.organization_id AND a.interview_id = i.id
         WHERE i.organization_id = '{org}' AND i.id = '{id}'")).await.unwrap();
    assert_eq!(state, "invited|3|timed_out|t|t|t");
    assert_eq!(
        ended_entries(&app).await,
        format!("{attempt}:system:official:1:timed_out")
    );
}

async fn ended_entries(app: &common::EnterpriseApp) -> String {
    testing::system_scalar(
        &app.pool,
        &format!(
            "SELECT COALESCE(string_agg(concat_ws(':', details->>'attempt_id', actor->>'kind',
               details->>'mode', details->>'number', details->>'status'), ','), '')
             FROM audit_logs WHERE organization_id='{}' AND action='interview.attempt_ended'",
            app.organization
        ),
    )
    .await
    .unwrap()
}

use ats_core::extensions::interviewer::{
    AiInterviewer, Invitation, RoomOperation, RoomResult, StaffOperation, StaffResult,
};
use ats_ee::interviewer::Interviewer;

fn service(app: &common::EnterpriseApp, key: Option<RoomKey>) -> Interviewer {
    let license = common::license_key(
        app.organization,
        &common::ALL_MODULES,
        "2099-01-01T00:00:00Z",
    );
    Interviewer::new(
        app.pool.clone(),
        common::licensed_extensions(&license).license,
        key,
        app.email.clone(),
        common::ORIGIN.to_owned(),
        app.clock.clone(),
    )
}

/// What the router does for one room request: admit the link, then call the provider.
async fn room_request(
    app: &common::EnterpriseApp,
    provider: &Interviewer,
    token: &str,
    ip: std::net::IpAddr,
    operation: RoomOperation,
) -> Result<RoomResult, Error> {
    let key = RoomKey::new([7; 32]);
    let now = ats_core::ai::Clock::now(app.clock.as_ref());
    let link = ats_core::interviews::room::admit(&app.pool, &key, token, ip, now).await?;
    provider.room(link, operation).await
}

fn install(app: &mut common::EnterpriseApp, key: RoomKey) {
    let mut extensions = common::licensed_extensions(&common::license_key(
        app.organization,
        &common::ALL_MODULES,
        "2099-01-01T00:00:00Z",
    ));
    extensions.interviewer = std::sync::Arc::new(service(app, Some(key)));
    app.set_extensions(extensions);
}

#[tokio::test]
async fn room_invite_consent_and_opt_out() {
    let mut app = common::EnterpriseApp::new().await;
    let (staff, fixture) = staff_application(&app).await;
    let candidate = fixture.candidate_id;
    let invite = || {
        StaffOperation::Invite(
            ApplicationId::from_uuid(fixture.application_id),
            Invitation {
                stage_id: fixture.interview_stage_id,
                question_count: 5,
                expires_in_days: 7,
                locale: None,
            },
        )
    };
    let key = RoomKey::new([7; 32]);
    let digest = testing::TenantDigest::interview_decisions();
    let before = digest.read(&app.pool).await;
    assert!(matches!(
        service(&app, None).staff(&staff, app.unit, invite()).await,
        Err(Error::Unavailable)
    ));
    install(&mut app, key.clone());
    let url = format!(
        "/v1/business-units/{}/applications/{}/recorded-interviews/ai",
        app.unit, fixture.application_id
    );
    let send = || {
        app.send(
            "POST",
            &url,
            Some(&app.owner_session),
            serde_json::json!({"stage_id":fixture.interview_stage_id}),
        )
    };
    let created = send().await;
    assert_eq!(created.status, 201, "{}", created.text);
    let id = InterviewId::from_uuid(serde_json::from_value(created.json["id"].clone()).unwrap());
    assert_eq!(digest.read(&app.pool).await, before);
    let duplicate = send().await;
    common::assert_problem(&duplicate, 409, "interview-already-open");
    assert_eq!(duplicate.json["interview_id"], created.json["id"]);
    let sent = app.email.sent();
    assert_eq!(sent.len(), 1);
    let body = sent[0].email.text_body();
    assert!(body.contains("Example job"));
    let token = body
        .split_once("/interview-room/open#token=")
        .unwrap()
        .1
        .split_whitespace()
        .next()
        .unwrap();
    let auth = format!("Interview {token}");
    let open = |value: String| {
        let app = &app;
        async move {
            app.send_with_auth(
                "GET",
                "/v1/interview-room",
                None,
                Some(&value),
                serde_json::Value::Null,
            )
            .await
        }
    };
    let room = open(auth.clone()).await;
    assert_eq!(room.status, 200);

    for invalid in [
        "bad".to_owned(),
        key.token(app.organization, id, 2),
        key.token(app.organization, InterviewId::new(), 1),
        key.token(ats_core::ids::OrganizationId::new(), id, 1),
    ] {
        common::assert_problem(
            &open(format!("Interview {invalid}")).await,
            401,
            "invalid-token",
        );
    }
    let notice = &room.json["notices"]["interview_recording"];
    let version = notice["version"].as_u64().unwrap();
    for (version, expected) in [(version + 1, 409), (version, 200)] {
        let response = app
            .send_with_auth(
                "POST",
                "/v1/interview-room/consent",
                None,
                Some(&auth),
                serde_json::json!({"notice_version": version, "notice_sha256": notice["sha256"]}),
            )
            .await;
        assert_eq!(response.status, expected, "{}", response.text);
    }
    let link = authenticate(&app.pool, &key, token).await.unwrap();
    let locked = link.lock(&app.pool, None).await.unwrap();
    locked.require_consent().unwrap();
    locked.commit().await.unwrap();
    assert_eq!(digest.read(&app.pool).await, before);
    app.email
        .fail_next(ats_core::email::EmailError::Unavailable);
    let response = app
        .send_with_auth(
            "POST",
            "/v1/interview-room/opt-out",
            None,
            Some(&auth),
            serde_json::Value::Null,
        )
        .await;
    assert_eq!(response.status, 200);
    common::assert_problem(&open(auth.clone()).await, 401, "invalid-token");
    assert_eq!(digest.read(&app.pool).await, before);
    assert_eq!(app.email.sent().len(), 1);
    let notice = queued_notice(&app, id).await;
    let provider = service(&app, Some(key));
    assert!(provider.deliver_opt_out(notice).await.is_err());
    provider.deliver_opt_out(notice).await.unwrap();
    provider.deliver_opt_out(notice).await.unwrap();
    assert_eq!(app.email.sent().len(), 2);
    assert_eq!(
        app.email.sent()[1].email.to()[0].address(),
        "owner@example.com"
    );
    assert!(matches!(
        link.lock(&app.pool, None).await,
        Err(Error::InvalidToken)
    ));
    let (org, application) = (app.organization, fixture.application_id);
    let source = testing::system_scalar(&app.pool, &format!("SELECT source FROM privacy_consents WHERE organization_id = '{org}' AND candidate_id = '{candidate}'")).await.unwrap();
    assert_eq!(source, "interview_room");
    let stage = testing::system_scalar(&app.pool, &format!("SELECT current_stage_id::text FROM applications WHERE organization_id = '{org}' AND id = '{application}'")).await.unwrap();
    assert_eq!(stage, fixture.applied_stage_id.to_string());
}

#[tokio::test]
async fn room_limits_count_invalid_ips_and_verified_interviews_separately() {
    let app = common::EnterpriseApp::new().await;
    let (id, _) = invitation(&app).await;
    let key = RoomKey::new([7; 32]);
    let auth = key.token(app.organization, id, 1);
    let provider = service(&app, Some(key));
    let ip = "192.0.2.1".parse().unwrap();
    for _ in 0..120 {
        assert!(matches!(
            room_request(&app, &provider, "invalid", ip, RoomOperation::Open).await,
            Err(Error::InvalidToken)
        ));
    }
    assert!(matches!(
        room_request(&app, &provider, &auth, ip, RoomOperation::Open).await,
        Err(Error::RateLimited(_))
    ));
    for n in 0..600u16 {
        let peer = std::net::Ipv4Addr::new(192, 0, 2, 2 + (n / 120) as u8).into();
        assert!(matches!(
            room_request(&app, &provider, &auth, peer, RoomOperation::Open).await,
            Ok(RoomResult::Open(_))
        ));
    }
    assert!(matches!(
        room_request(
            &app,
            &provider,
            &auth,
            "192.0.2.10".parse().unwrap(),
            RoomOperation::Open
        )
        .await,
        Err(Error::RateLimited(_))
    ));
}

proptest::proptest! {
    #[test]
    fn room_tokens_bind_each_tenant(
        org in proptest::prelude::any::<[u8; 16]>(),
        other in proptest::prelude::any::<[u8; 16]>(),
        id in proptest::prelude::any::<[u8; 16]>(),
        version in 1..=i32::MAX
    ) {
        use ats_core::ids::OrganizationId;
        proptest::prop_assume!(org != other);
        let key = RoomKey::new([7; 32]);
        let id = InterviewId::from_uuid(Uuid::from_bytes(id));
        let token = key.token(OrganizationId::from_uuid(Uuid::from_bytes(org)), id, version);
        let foreign = key.token(OrganizationId::from_uuid(Uuid::from_bytes(other)), id, version);
        proptest::prop_assert_ne!(token, foreign);
    }
}

#[test]
fn room_disclosure_is_published_in_every_pack_and_locale() {
    use ats_core::country_packs::{CountryPackRegistry, NoticeLocale};
    for pack in CountryPackRegistry::packs() {
        for locale in NoticeLocale::ALL {
            let disclosure = pack
                .interview_disclosures()
                .iter()
                .find(|d| d.locale == locale)
                .unwrap();
            assert_eq!(disclosure.version, 1);
            assert!(disclosure.text.contains("AI") || disclosure.text.contains("IA"));
            let expected = match locale {
                NoticeLocale::EnUs => {
                    "6bcead2fae558fdc0dd5815412e6ff6e5736712306a7a16eac789600dd08f932"
                }
                NoticeLocale::PtBr => {
                    "f6e27ba374096c27f8f315eeb91baab12079824729bbb0f7e730dbd2a5366bc4"
                }
            };
            assert_eq!(disclosure.sha256_hex(), expected);
            assert!(!pack.practice_question(locale).is_empty());
        }
    }
}

async fn staff_application(
    app: &common::EnterpriseApp,
) -> (
    ats_core::auth::sessions::StaffPrincipal,
    pipeline::PipelineApplicationFixture,
) {
    use ats_core::auth::sessions::{SessionToken, resolve};
    let candidate = testing::insert_candidate(
        &app.pool,
        app.organization,
        app.unit,
        app.owner,
        "Candidate",
        "candidate@example.test",
        common::now(),
    )
    .await;
    let fixture = pipeline::insert_application(
        &app.pool,
        app.organization,
        app.unit,
        candidate,
        app.owner,
        common::now(),
    )
    .await;
    let staff = resolve(
        &app.pool,
        &SessionToken::from_cookie_value(&app.owner_session).unwrap(),
        common::now(),
    )
    .await
    .unwrap()
    .unwrap()
    .1
    .unwrap();
    (staff, fixture)
}

#[tokio::test]
async fn room_mailpit_resend_and_cancel_revoke_tokens() {
    use ats_core::{
        email::{Mailbox, SmtpSender},
        testing::mailpit::Mailpit,
    };
    use sha2::{Digest, Sha256};
    let app = common::EnterpriseApp::new().await;
    let (staff, fixture) = staff_application(&app).await;
    let mailpit = Mailpit::from_env();
    let sender = SmtpSender::new(
        &mailpit.smtp_settings(),
        Mailbox::new("interviews@example.test").unwrap(),
    )
    .unwrap();
    let key = RoomKey::new([7; 32]);
    let license = common::license_key(
        app.organization,
        &common::ALL_MODULES,
        "2099-01-01T00:00:00Z",
    );
    let provider = Interviewer::new(
        app.pool.clone(),
        common::licensed_extensions(&license).license,
        Some(key.clone()),
        std::sync::Arc::new(sender),
        common::ORIGIN.to_owned(),
        app.clock.clone(),
    );
    let digest = testing::TenantDigest::interview_decisions();
    let before = digest.read(&app.pool).await;
    let operation = StaffOperation::Invite(
        ApplicationId::from_uuid(fixture.application_id),
        Invitation {
            stage_id: fixture.interview_stage_id,
            question_count: 5,
            expires_in_days: 7,
            locale: None,
        },
    );
    let StaffResult::Interview(meta) = provider.staff(&staff, app.unit, operation).await.unwrap()
    else {
        panic!()
    };
    let id = InterviewId::from_uuid(meta.id);
    let auth = |version| key.token(app.organization, id, version);
    let ip = "192.0.2.4".parse().unwrap();
    for version in [1, 2] {
        if version == 2 {
            provider
                .staff(&staff, app.unit, StaffOperation::Resend(id))
                .await
                .unwrap();
            assert!(matches!(
                room_request(&app, &provider, &auth(1), ip, RoomOperation::Open).await,
                Err(Error::InvalidToken)
            ));
        }
        let message_id = format!(
            "{:x}@example.test",
            Sha256::digest(format!("interview.{id}.{version}"))
        );
        let message = mailpit
            .find_by_message_id(&message_id, std::time::Duration::from_secs(10))
            .await;
        assert_eq!(message.to[0].address, "candidate@example.test");
        assert!(message.text.contains(&format!(
            "/interview-room/open#token={}",
            key.token(app.organization, id, version)
        )));
        assert!(message.text.contains("human interview"));
        assert_eq!(digest.read(&app.pool).await, before);
        assert!(matches!(
            room_request(&app, &provider, &auth(version), ip, RoomOperation::Open).await,
            Ok(RoomResult::Open(_))
        ));
    }
    provider
        .staff(&staff, app.unit, StaffOperation::Cancel(id))
        .await
        .unwrap();
    assert_eq!(digest.read(&app.pool).await, before);
    assert!(matches!(
        room_request(&app, &provider, &auth(2), ip, RoomOperation::Open).await,
        Err(Error::InvalidToken)
    ));
    assert!(matches!(
        provider
            .staff(&staff, app.unit, StaffOperation::Cancel(id))
            .await,
        Err(Error::StateConflict)
    ));
}

#[tokio::test]
async fn concurrent_practice_starts_consume_only_one_attempt() {
    let mut app = common::EnterpriseApp::new().await;
    let (id, auth) = consented_room(&mut app).await;
    let open = || planner_request(&app, &auth, "GET", "", serde_json::Value::Null);
    let start = || start_mode(&app, &auth, "practice");
    let (first, second) = tokio::join!(start(), start());
    let (created, refused) = if first.status == 201 {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(created.status, 201, "{}", created.text);
    common::assert_problem(&refused, 409, "attempt-in-progress");
    assert_eq!(refused.json["attempt_id"], created.json["id"]);
    assert_eq!(created.json["number"], 1);
    assert_eq!(created.json["mode"], "practice");
    assert!(
        created.json["question"]["text"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    let room = open().await;
    assert_eq!(room.json["attempts"]["practice_used"], 1);
    assert_eq!(room.json["attempts"]["official_used"], 0);
    assert_eq!(room.json["current_attempt"]["id"], created.json["id"]);
    assert_eq!(
        room.json["current_attempt"]["question"],
        created.json["question"]
    );
    let job = testing::system_scalar(
        &app.pool,
        "SELECT (input->'step_input')::text FROM underway.task
         WHERE task_queue_name = 'interviews.attempt_deadline' AND delay = interval '150 seconds'",
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&job).unwrap(),
        serde_json::json!({
            "organization_id":app.organization.as_uuid(), "business_unit_id":app.unit.as_uuid(),
            "interview_id":id.as_uuid(), "attempt_id":created.json["id"]
        })
    );
}

#[tokio::test]
async fn room_expiry_blocks_starts_and_sweep_revokes_an_idle_link() {
    let app = common::EnterpriseApp::new().await;
    let (id, _) = invitation(&app).await;
    let key = RoomKey::new([7; 32]);
    let auth = key.token(app.organization, id, 1);
    let link = authenticate(&app.pool, &key, &auth).await.unwrap();
    let mut tx = testing::tenant_tx(&app.pool, app.organization).await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE interviews SET expires_at = clock_timestamp() - interval '1 minute'
        WHERE organization_id = '{}' AND id = '{id}'",
            app.organization
        ),
    )
    .await;
    tx.commit().await.unwrap();
    let digest = testing::TenantDigest::interview_decisions();
    let before = digest.read(&app.pool).await;
    let locked = link.lock(&app.pool, None).await.unwrap();
    assert!(matches!(locked.require_start(), Err(Error::StateConflict)));
    locked.commit().await.unwrap();
    assert!(
        ats_ee::interviewer::expire(&app.pool, app.organization, app.unit, id)
            .await
            .unwrap()
    );
    assert_eq!(digest.read(&app.pool).await, before);
    assert!(
        !ats_ee::interviewer::expire(&app.pool, app.organization, app.unit, id)
            .await
            .unwrap()
    );
    assert!(matches!(
        link.lock(&app.pool, None).await,
        Err(Error::InvalidToken)
    ));
}

#[tokio::test]
async fn room_opt_out_erases_every_attempt_and_does_not_change_the_application() {
    let app = common::EnterpriseApp::new().await;
    let (id, application) = invitation(&app).await;
    let key = RoomKey::new([7; 32]);
    let auth = key.token(app.organization, id, 1);
    let link = authenticate(&app.pool, &key, &auth).await.unwrap();
    let (org, unit) = (app.organization, app.unit);
    let active = Uuid::new_v4();
    let timed_out = Uuid::new_v4();
    let mut tx = testing::tenant_tx(&app.pool, org).await;
    for (number, attempt, status, end) in [
        (1, timed_out, "timed_out", "clock_timestamp()"),
        (2, active, "in_progress", "NULL"),
    ] {
        let key = format!(
            "orgs/{org}/interviews/{id}/attempts/{attempt}/recordings/{}",
            Uuid::new_v4()
        );
        testing::execute_plain(&mut tx,&format!(
            "INSERT INTO interview_attempts (id, organization_id,business_unit_id,interview_id,
                mode,number,status,started_at,deadline_at,ended_at,recording_object_key,recording_size_bytes,plan)
             VALUES ('{attempt}','{org}','{unit}','{id}','official',{number},'{status}',clock_timestamp(),
                clock_timestamp() + interval '1 minute',{end},'{key}',1,'[]')")).await;
        testing::execute_plain(&mut tx,&format!(
            "INSERT INTO interview_turns (id, organization_id, business_unit_id, attempt_id,seq,
                kind, question_id, text, start_ms,end_ms,created_at)
             VALUES (gen_random_uuid(),'{org}','{unit}','{attempt}',1,'answer','1','Answer',0,1,clock_timestamp())")).await;
    }
    tx.commit().await.unwrap();
    let digest = testing::TenantDigest::interview_decisions();
    let before = digest.read(&app.pool).await;
    let provider = service(&app, Some(key));
    let ip = "192.0.2.4".parse().unwrap();
    let staff = ats_core::auth::sessions::resolve(
        &app.pool,
        &ats_core::auth::sessions::SessionToken::from_cookie_value(&app.owner_session).unwrap(),
        common::now(),
    )
    .await
    .unwrap()
    .unwrap()
    .1
    .unwrap();
    let StaffResult::Attempts(history) = provider
        .staff(&staff, unit, StaffOperation::Attempts(id))
        .await
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(history.items.len(), 2);
    let summary = serde_json::to_value(&history.items[0]).unwrap();
    assert_eq!(summary["id"], timed_out.to_string());
    assert_eq!(summary["mode"], "official");
    assert_eq!(summary["number"], 1);
    assert_eq!(summary["status"], "timed_out");
    assert!(
        summary["started_at"].is_string()
            && summary["deadline_at"].is_string()
            && summary["ended_at"].is_string()
    );
    assert_eq!(summary.as_object().unwrap().len(), 7);
    let foreign = testing::create_business_unit(&app.pool, org, "Other").await;
    assert!(
        provider
            .staff(&staff, foreign, StaffOperation::Attempts(id))
            .await
            .is_err()
    );
    let attempt_id = ats_core::ids::InterviewAttemptId::from_uuid(active);
    let locked = link.lock(&app.pool, Some(attempt_id)).await.unwrap();
    assert_eq!(locked.application_id(), application);
    assert_eq!(locked.active_attempt(), Some(attempt_id));
    assert!(matches!(
        locked.require_active(attempt_id),
        Err(Error::ConsentRequired)
    ));
    locked.commit().await.unwrap();
    assert!(
        !ats_ee::interviewer::expire(&app.pool, org, unit, id)
            .await
            .unwrap()
    );
    assert!(matches!(
        room_request(&app, &provider, &auth, ip, RoomOperation::OptOut).await,
        Ok(RoomResult::OptedOut(_))
    ));
    assert!(matches!(
        link.lock(&app.pool, Some(attempt_id)).await,
        Err(Error::InvalidToken)
    ));
    let notice = queued_notice(&app, id).await;
    app.email
        .fail_next(ats_core::email::EmailError::Unavailable);
    assert!(provider.deliver_opt_out(notice).await.is_err());
    provider.deliver_opt_out(notice).await.unwrap();
    provider.deliver_opt_out(notice).await.unwrap();
    assert_eq!(app.email.sent().len(), 1);
    let state = testing::system_scalar(
        &app.pool,
        &format!(
            "SELECT concat_ws('|',status,plan IS NULL, recording_object_key IS NULL,
            (SELECT count(*) FROM interview_turns WHERE organization_id = '{org}'),
            (SELECT count(*) FROM object_deletions WHERE organization_id = '{org}'))
         FROM interview_attempts WHERE organization_id = '{org}' AND id = '{active}'"
        ),
    )
    .await
    .unwrap();
    assert_eq!(state, "ended_by_candidate|t|t|0|2");
    // The attempt that had already ended gets no second entry.
    assert_eq!(
        ended_entries(&app).await,
        format!("{active}:candidate:official:2:ended_by_candidate")
    );
    assert_eq!(digest.read(&app.pool).await, before);
}

#[tokio::test]
async fn room_refuses_an_unlicensed_organization_and_a_foreign_attempt() {
    let app = common::EnterpriseApp::new().await;
    let (id, _) = invitation(&app).await;
    let key = RoomKey::new([7; 32]);
    let auth = key.token(app.organization, id, 1);
    let link = authenticate(&app.pool, &key, &auth).await.unwrap();
    assert!(matches!(
        link.lock(&app.pool, Some(ats_core::ids::InterviewAttemptId::new()))
            .await,
        Err(Error::StateConflict)
    ));
    let provider = Interviewer::new(
        app.pool.clone(),
        common::licensed_extensions("").license,
        Some(key),
        app.email.clone(),
        common::ORIGIN.to_owned(),
        app.clock.clone(),
    );
    assert!(matches!(
        room_request(
            &app,
            &provider,
            &auth,
            "192.0.2.1".parse().unwrap(),
            RoomOperation::Open
        )
        .await,
        Err(Error::Disabled)
    ));
}

async fn queued_notice(
    app: &common::EnterpriseApp,
    id: InterviewId,
) -> ats_core::interviews::room::OptOutNotice {
    let input = testing::system_scalar(&app.pool, "SELECT (input->'step_input')::text FROM underway.task WHERE task_queue_name = 'interviews.opt_out_notice'").await.unwrap();
    let input: serde_json::Value = serde_json::from_str(&input).unwrap();
    assert_eq!(
        input,
        serde_json::json!({"organization_id":app.organization.as_uuid(),"business_unit_id":app.unit.as_uuid(),"interview_id":id.as_uuid()})
    );
    serde_json::from_value(input).unwrap()
}

#[tokio::test]
async fn room_reinvites_after_withdrawal_before_purge() {
    use ats_core::{
        country_packs::Purpose,
        interviews::privacy::{PurgeConsent, purge_consent},
        privacy::consents::ConsentAction,
    };
    let mut app = common::EnterpriseApp::new().await;
    let (_, fixture) = staff_application(&app).await;
    install(&mut app, RoomKey::new([7; 32]));
    let url = format!(
        "/v1/business-units/{}/applications/{}/recorded-interviews/ai",
        app.unit, fixture.application_id
    );
    let invite = || {
        app.send(
            "POST",
            &url,
            Some(&app.owner_session),
            serde_json::json!({"stage_id":fixture.interview_stage_id}),
        )
    };
    let consent = |action, at| {
        testing::ai_feature::append_consent(
            &app.pool,
            app.organization,
            app.unit,
            fixture.candidate_id,
            Purpose::InterviewRecording,
            action,
            1,
            None,
            at,
        )
    };
    let old = invite().await;
    assert_eq!(old.status, 201);
    let at: jiff::Timestamp =
        testing::system_scalar(&app.pool, "SELECT to_jsonb(clock_timestamp()) #>> '{}'")
            .await
            .unwrap()
            .parse()
            .unwrap();
    consent(ConsentAction::Granted, at).await;
    let withdrawn = consent(
        ConsentAction::Withdrawn,
        at.checked_add(jiff::SignedDuration::from_micros(1))
            .unwrap(),
    )
    .await;
    consent(
        ConsentAction::Granted,
        at.checked_add(jiff::SignedDuration::from_micros(2))
            .unwrap(),
    )
    .await;
    let fresh = invite().await;
    assert_eq!(fresh.status, 201, "{}", fresh.text);
    assert_ne!(fresh.json["id"], old.json["id"]);
    purge_consent(
        &app.pool,
        PurgeConsent {
            organization_id: app.organization.as_uuid(),
            business_unit_id: app.unit.as_uuid(),
            candidate_id: fixture.candidate_id.as_uuid(),
            withdrawal_id: withdrawn.id.as_uuid(),
        },
        common::now(),
    )
    .await
    .unwrap();
    let duplicate = invite().await;
    common::assert_problem(&duplicate, 409, "interview-already-open");
    assert_eq!(duplicate.json["interview_id"], fresh.json["id"]);
    let status = testing::system_scalar(
        &app.pool,
        &format!(
            "SELECT status FROM interviews WHERE organization_id = '{}' AND id = '{}'",
            app.organization,
            old.json["id"].as_str().unwrap()
        ),
    )
    .await
    .unwrap();
    assert_eq!(status, "purged");
}

#[tokio::test]
async fn room_scheduled_erasure_returns_a_plain_conflict() {
    let mut app = common::EnterpriseApp::new().await;
    let (_, fixture) = staff_application(&app).await;
    install(&mut app, RoomKey::new([7; 32]));
    let mut tx = testing::tenant_tx(&app.pool, app.organization).await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE candidates SET country_code = 'US' WHERE organization_id = '{}' AND id = '{}'",
            app.organization, fixture.candidate_id
        ),
    )
    .await;
    tx.commit().await.unwrap();
    let erased = app
        .send(
            "POST",
            &format!(
                "/v1/business-units/{}/candidates/{}/erasure",
                app.unit, fixture.candidate_id
            ),
            Some(&app.owner_session),
            serde_json::json!({"confirm":true}),
        )
        .await;
    assert_eq!(erased.json["status"], "scheduled", "{}", erased.text);
    let result = app
        .send(
            "POST",
            &format!(
                "/v1/business-units/{}/applications/{}/recorded-interviews/ai",
                app.unit, fixture.application_id
            ),
            Some(&app.owner_session),
            serde_json::json!({"stage_id":fixture.interview_stage_id}),
        )
        .await;
    common::assert_problem(&result, 409, "interview-state-conflict");
    assert!(result.json.get("interview_id").is_none());
}

async fn consented_room(app: &mut common::EnterpriseApp) -> (InterviewId, String) {
    let (id, _) = invitation(app).await;
    let key = RoomKey::new([7; 32]);
    let auth = format!("Interview {}", key.token(app.organization, id, 1));
    install(app, key);
    let start = || start_mode(app, &auth, "practice");
    common::assert_problem(&start().await, 409, "consent-required");
    let room = planner_request(app, &auth, "GET", "", serde_json::Value::Null).await;
    let notice = &room.json["notices"]["interview_recording"];
    let grant = planner_request(
        app,
        &auth,
        "POST",
        "/consent",
        serde_json::json!({
            "notice_version":notice["version"], "notice_sha256":notice["sha256"]
        }),
    )
    .await;
    assert_eq!(grant.status, 200);
    (id, auth)
}

async fn planner_request(
    app: &common::EnterpriseApp,
    auth: &str,
    method: &str,
    path: &str,
    body: serde_json::Value,
) -> common::Response {
    app.send_with_auth(
        method,
        &format!("/v1/interview-room{path}"),
        None,
        Some(auth),
        body,
    )
    .await
}

async fn start_mode(app: &common::EnterpriseApp, auth: &str, mode: &str) -> common::Response {
    planner_request(
        app,
        auth,
        "POST",
        "/attempts",
        serde_json::json!({"mode":mode}),
    )
    .await
}

async fn end_attempt(
    app: &common::EnterpriseApp,
    auth: &str,
    id: &serde_json::Value,
) -> common::Response {
    planner_request(
        app,
        auth,
        "POST",
        &format!("/attempts/{}/end", id.as_str().unwrap()),
        serde_json::Value::Null,
    )
    .await
}

#[tokio::test]
async fn practice_end_erases_turns_and_preserves_the_official_budget() {
    let mut app = common::EnterpriseApp::new().await;
    let (id, auth) = consented_room(&mut app).await;
    for number in 1..=3 {
        let attempt = start_mode(&app, &auth, "practice").await;
        assert_eq!(attempt.json["number"], number);
        let end = end_attempt(&app, &auth, &attempt.json["id"]).await;
        assert_eq!(end.status, 200, "{}", end.text);
        assert_eq!(end.json["status"], "ended_by_candidate");
        assert!(end.json["question"].is_null());
        assert_eq!(end.json["deadline_at"], attempt.json["deadline_at"]);
    }
    let refused = start_mode(&app, &auth, "practice").await;
    common::assert_problem(&refused, 409, "attempts-exhausted");
    assert_eq!(refused.json["mode"], "practice");
    assert_eq!(refused.json["limit"], 3);
    let room = planner_request(&app, &auth, "GET", "", serde_json::Value::Null).await;
    assert_eq!(room.json["attempts"]["official_used"], 0);
    assert!(room.json["current_attempt"].is_null());
    let count = testing::system_scalar(
        &app.pool,
        &format!(
            "SELECT count(*)::text FROM interview_turns t JOIN interview_attempts a
         ON a.organization_id=t.organization_id AND a.id=t.attempt_id
         WHERE a.organization_id='{}' AND a.interview_id='{id}'",
            app.organization
        ),
    )
    .await
    .unwrap();
    assert_eq!(count, "0");
}

async fn practice_deadline(
    app: &mut common::EnterpriseApp,
) -> (String, ats_ee::interviewer::AttemptDeadline) {
    let (id, auth) = consented_room(app).await;
    let attempt = start_mode(app, &auth, "practice").await;
    assert_eq!(attempt.status, 201);
    (
        auth,
        ats_ee::interviewer::AttemptDeadline {
            organization_id: app.organization.as_uuid(),
            business_unit_id: app.unit.as_uuid(),
            interview_id: id.as_uuid(),
            attempt_id: attempt.json["id"].as_str().unwrap().parse().unwrap(),
        },
    )
}

async fn move_deadline(
    app: &common::EnterpriseApp,
    job: &ats_ee::interviewer::AttemptDeadline,
    seconds_ago: i32,
) {
    let mut tx = testing::tenant_tx(&app.pool, app.organization).await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE interview_attempts SET started_at=clock_timestamp()-interval '4 minutes',
            deadline_at=clock_timestamp()-interval '{seconds_ago} seconds'
            WHERE organization_id='{}' AND id='{}'",
            app.organization, job.attempt_id
        ),
    )
    .await;
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn deadline_job_respects_grace_and_rejects_a_late_turn_commit() {
    use ats_core::ids::InterviewAttemptId;
    use ats_ee::interviewer::{Finish, attempt_deadline};
    let mut app = common::EnterpriseApp::new().await;
    let (auth, job) = practice_deadline(&mut app).await;
    let id = InterviewAttemptId::from_uuid(job.attempt_id);
    let link = authenticate(
        &app.pool,
        &RoomKey::new([7; 32]),
        auth.strip_prefix("Interview ").unwrap(),
    )
    .await
    .unwrap();
    let claim = link.lock(&app.pool, Some(id)).await.unwrap();
    claim.require_active(id).unwrap();
    claim.commit().await.unwrap();
    let queued = "SELECT count(*)::text FROM underway.task WHERE task_queue_name='interviews.attempt_deadline'";
    assert_eq!(
        testing::system_scalar(&app.pool, queued).await.unwrap(),
        "1"
    );
    // A job that runs early leaves the attempt open and schedules itself again.
    assert!(!attempt_deadline(&app.pool, job).await.unwrap());
    assert_eq!(
        testing::system_scalar(&app.pool, queued).await.unwrap(),
        "2"
    );
    move_deadline(&app, &job, 31).await;
    let (one, two) = tokio::join!(
        attempt_deadline(&app.pool, job),
        attempt_deadline(&app.pool, job)
    );
    assert_ne!(one.unwrap(), two.unwrap());
    let late = link.lock(&app.pool, Some(id)).await.unwrap();
    assert!(matches!(
        late.finish(id, Finish::Completed).await,
        Err(Error::StateConflict)
    ));
    let status = testing::system_scalar(
        &app.pool,
        &format!(
            "SELECT status FROM interview_attempts WHERE organization_id='{}' AND id='{id}'",
            app.organization
        ),
    )
    .await
    .unwrap();
    assert_eq!(status, "timed_out");
    let next = start_mode(&app, &auth, "practice").await;
    assert_eq!(next.json["number"], 2);
    assert!(!attempt_deadline(&app.pool, job).await.unwrap());
}

#[tokio::test]
async fn sweep_recovers_a_lost_deadline_but_keeps_an_active_expired_invitation() {
    use ats_ee::interviewer::expire_sweep;
    let mut app = common::EnterpriseApp::new().await;
    let (auth, job) = practice_deadline(&mut app).await;
    let mut tx = testing::tenant_tx(&app.pool, app.organization).await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE interviews SET expires_at=clock_timestamp()-interval '1 second'
        WHERE organization_id='{}' AND id='{}'",
            app.organization, job.interview_id
        ),
    )
    .await;
    tx.commit().await.unwrap();
    assert_eq!(expire_sweep(&app.pool).await.unwrap(), 0);
    let open = planner_request(&app, &auth, "GET", "", serde_json::Value::Null).await;
    assert_eq!(
        open.json["current_attempt"]["id"],
        job.attempt_id.to_string()
    );
    move_deadline(&app, &job, 31).await;
    assert_eq!(expire_sweep(&app.pool).await.unwrap(), 1);
    assert_eq!(expire_sweep(&app.pool).await.unwrap(), 0);
    let status = testing::system_scalar(
        &app.pool,
        &format!(
            "SELECT i.status || ':' || a.status FROM interviews i JOIN interview_attempts a
         ON a.organization_id=i.organization_id AND a.interview_id=i.id
         WHERE i.organization_id='{}' AND a.id='{}'",
            app.organization, job.attempt_id
        ),
    )
    .await
    .unwrap();
    assert_eq!(status, "expired:timed_out");
}

#[tokio::test]
async fn answer_receipt_uses_the_inclusive_grace_boundary() {
    use ats_core::ids::InterviewAttemptId;
    let mut app = common::EnterpriseApp::new().await;
    let (auth, job) = practice_deadline(&mut app).await;
    let id = InterviewAttemptId::from_uuid(job.attempt_id);
    let link = authenticate(
        &app.pool,
        &RoomKey::new([7; 32]),
        auth.strip_prefix("Interview ").unwrap(),
    )
    .await
    .unwrap();
    let open = planner_request(&app, &auth, "GET", "", serde_json::Value::Null).await;
    let deadline: jiff::Timestamp = open.json["current_attempt"]["deadline_at"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    for seconds in [29, 30] {
        let at = deadline
            .checked_add(std::time::Duration::from_secs(seconds))
            .unwrap();
        let room = link.lock(&app.pool, Some(id)).await.unwrap();
        room.admit_answer(id, at)
            .await
            .unwrap()
            .commit()
            .await
            .unwrap();
    }
    let late = deadline
        .checked_add(std::time::Duration::from_secs(31))
        .unwrap();
    let room = link.lock(&app.pool, Some(id)).await.unwrap();
    assert!(matches!(
        room.admit_answer(id, late).await,
        Err(Error::TimeOver)
    ));
    let open = planner_request(&app, &auth, "GET", "", serde_json::Value::Null).await;
    assert!(open.json["current_attempt"].is_null());
}

#[tokio::test]
async fn official_attempts_use_the_fallback_and_stop_after_two_early_ends() {
    let mut app = common::EnterpriseApp::new().await;
    let (id, auth) = consented_room(&mut app).await;
    let before = testing::TenantDigest::interview_decisions()
        .read(&app.pool)
        .await;
    for number in 1..=2 {
        let attempt = start_mode(&app, &auth, "official").await;
        assert_eq!(attempt.status, 201, "{}", attempt.text);
        assert_eq!(attempt.json["number"], number);
        assert_eq!(attempt.json["total"], 5);
        let start: jiff::Timestamp = attempt.json["started_at"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        let end: jiff::Timestamp = attempt.json["deadline_at"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(end.duration_since(start).as_secs(), 1320);
        let open = planner_request(&app, &auth, "GET", "", serde_json::Value::Null).await;
        assert_eq!(
            open.json["current_attempt"]["question"],
            attempt.json["question"]
        );
        assert_eq!(open.json["status"], "in_progress");
        let ended = end_attempt(&app, &auth, &attempt.json["id"]).await;
        assert_eq!(ended.status, 200, "{}", ended.text);
        assert_eq!(ended.json["status"], "ended_by_candidate");
    }
    let refused = start_mode(&app, &auth, "official").await;
    common::assert_problem(&refused, 409, "attempts-exhausted");
    assert_eq!(refused.json["limit"], 2);
    let state = testing::system_scalar(
        &app.pool,
        &format!(
            "SELECT status || ':' || (transcript_segments_json IS NULL)::text FROM interviews
         WHERE organization_id='{}' AND id='{id}'",
            app.organization
        ),
    )
    .await
    .unwrap();
    assert_eq!(state, "incomplete:true");
    assert_eq!(
        before,
        testing::TenantDigest::interview_decisions()
            .read(&app.pool)
            .await
    );
}

async fn with_planner(
    app: &mut common::EnterpriseApp,
    id: InterviewId,
) -> (std::sync::Arc<ats_core::ai::FakeProvider>, Uuid) {
    use std::sync::Arc;
    let fake = Arc::new(ats_core::ai::FakeProvider::new());
    let gateway = testing::ai_feature::fake_gateway(
        fake.clone(),
        Arc::new(ats_core::ai::ManualClock::new(common::now()).holding_every_sleep()),
    )
    .with_authorization_pool(app.pool.clone());
    let mut extensions = common::licensed_extensions(&common::license_key(
        app.organization,
        &common::ALL_MODULES,
        "2099-01-01T00:00:00Z",
    ));
    extensions.interviewer = Arc::new(
        service(app, Some(RoomKey::new([7; 32]))).with_planner(gateway, testing::digest_keys()),
    );
    app.set_extensions(extensions);
    let criterion = Uuid::new_v4();
    let requirements =
        serde_json::json!({"criteria":[{"id":criterion,"weight":100,"name":"Debugging"}]});
    let mut tx = testing::tenant_tx(&app.pool, app.organization).await;
    testing::execute_plain(&mut tx, &format!(
        "UPDATE jobs SET requirements_json='{requirements}'::jsonb
         WHERE organization_id='{}' AND id=(SELECT job_id FROM interviews WHERE organization_id='{}' AND id='{id}')",app.organization,app.organization
    )).await;
    tx.commit().await.unwrap();
    fake.respond_for(ats_ee::interviewer::question_plan::PURPOSE, serde_json::json!({"questions":[
        {"text":"Describe a past debugging task.","criterion_id":criterion,"anchor":{"kind":"skill","name":"Rust"}},
        {"text":"What happened during that project?","criterion_id":criterion,"anchor":{"kind":"position","index":0}},
        {"text":"How did you resolve the issue?","criterion_id":criterion,"anchor":{"kind":"position","index":99}}
    ]}));
    (fake, criterion)
}

#[tokio::test]
async fn official_planning_without_scoring_consent_drops_profile_anchors() {
    let mut app = common::EnterpriseApp::new().await;
    let (id, auth) = consented_room(&mut app).await;
    // The profile is stored and parsed, but the scoring grant is withdrawn.
    permit_profile(&app, id).await;
    withdraw_scoring(&app, &auth).await;
    let (fake, _) = with_planner(&mut app, id).await;
    let attempt = start_mode(&app, &auth, "official").await;
    assert_eq!(attempt.status, 201, "{}", attempt.text);
    assert_eq!(
        attempt.json["question"]["text"],
        "Describe a past debugging task."
    );
    let requests = fake.requests();
    assert_eq!(requests.len(), 1);
    assert!(!requests[0].content.contains("Candidate"));
    assert!(!requests[0].content.contains("Engineer"));
    assert!(!requests[0].content.contains("Rust"));
    let plan = testing::system_scalar(&app.pool, &format!(
        "SELECT plan::text FROM interview_attempts WHERE organization_id='{}' AND interview_id='{id}'", app.organization
    )).await.unwrap();
    let plan: Vec<serde_json::Value> = serde_json::from_str(&plan).unwrap();
    assert_eq!(plan.len(), 5);
    assert!(
        plan.iter()
            .all(|item| item["anchor"]["kind"] == "criterion")
    );
}

async fn permit_profile(app: &common::EnterpriseApp, id: InterviewId) {
    use ats_core::{country_packs::Purpose, privacy::consents::ConsentAction};
    let candidate = authenticate(
        &app.pool,
        &RoomKey::new([7; 32]),
        &RoomKey::new([7; 32]).token(app.organization, id, 1),
    )
    .await
    .unwrap()
    .candidate_id();
    let grant = testing::ai_feature::append_consent(
        &app.pool,
        app.organization,
        app.unit,
        candidate,
        Purpose::AiScoring,
        ConsentAction::Granted,
        1,
        None,
        common::now(),
    )
    .await;
    insert_profile(
        app,
        app.organization,
        app.unit,
        id,
        candidate,
        grant.id,
        "Rust",
    )
    .await;
}

async fn insert_profile(
    app: &common::EnterpriseApp,
    org: ats_core::ids::OrganizationId,
    unit: ats_core::ids::BusinessUnitId,
    id: InterviewId,
    candidate: ats_core::ids::CandidateId,
    grant: ats_core::ids::ConsentId,
    skill: &str,
) {
    let document = Uuid::new_v4();
    let mut tx = testing::tenant_tx(&app.pool, org).await;
    let profile = serde_json::json!({"version":1,"positions":[{"title":"Engineer","employer":"EmployerCanary","start":"2020-01"}],"skills":[{"name":skill}]});
    testing::execute_plain(&mut tx,&format!(
        "INSERT INTO candidate_documents (id,organization_id,business_unit_id,candidate_id,application_id,kind,object_key,
          content_kind,size_bytes,sha256,created_at,channel,review_status)
         SELECT '{document}','{org}','{unit}','{candidate}',application_id,'resume','orgs/{org}/resumes/{document}',
            'pdf',10,encode(sha256(convert_to('{document}','UTF8')),'hex'),clock_timestamp(),'staff_upload','accepted'
         FROM interviews WHERE organization_id='{org}' AND id='{id}'"
    )).await;
    testing::execute_plain(&mut tx,&format!(
        "INSERT INTO resume_parses (id,organization_id,business_unit_id,candidate_id,document_id,status,extractor,
           parser_version,source_text,source_text_sha256,parsed_profile_json,consent_grant_id,received_on,created_at,completed_at)
         VALUES (gen_random_uuid(),'{org}','{unit}','{candidate}','{document}','succeeded','pdf_text','rp1',
         'SourceCanary',sha256(convert_to('SourceCanary','UTF8')),'{profile}'::jsonb,'{}','2026-12-01',clock_timestamp(),clock_timestamp())",grant
    )).await;
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn official_planning_projects_only_permitted_anchors() {
    let mut app = common::EnterpriseApp::new().await;
    let (id, auth) = consented_room(&mut app).await;
    permit_profile(&app, id).await;
    let (fake, _) = with_planner(&mut app, id).await;
    let response = start_mode(&app, &auth, "official").await;
    assert_eq!(response.status, 201, "{}", response.text);
    let requests = fake.requests();
    assert_eq!(requests.len(), 1);
    let content = &requests[0].content;
    assert!(content.contains("Rust") && content.contains("Engineer"));
    assert!(!content.contains("Canary") && !content.contains("candidate@example.test"));
    let plan = testing::system_scalar(&app.pool, &format!(
        "SELECT plan::text FROM interview_attempts WHERE organization_id='{}' AND interview_id='{id}'",app.organization
    )).await.unwrap();
    let plan: serde_json::Value = serde_json::from_str(&plan).unwrap();
    assert_eq!(plan[0]["anchor"]["kind"], "skill");
    assert_eq!(plan[1]["anchor"]["kind"], "position");
    assert_eq!(plan[2]["anchor"]["kind"], "criterion");
}

#[tokio::test]
async fn official_planning_discards_late_results_after_revocation() {
    use ats_core::{ai::FakeStep, country_packs::Purpose, privacy::consents::ConsentAction};
    use std::sync::Arc;
    for action in [
        "resend",
        "cancel",
        "opt_out",
        "expiry",
        "deadline",
        "correction",
        "recording",
        "scoring",
    ] {
        let mut app = common::EnterpriseApp::new().await;
        let (id, auth) = consented_room(&mut app).await;
        if action == "scoring" {
            permit_profile(&app, id).await;
        }
        let (fake, criterion) = with_planner(&mut app, id).await;
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let output = serde_json::json!({"questions":[{"text":"LateCanary","criterion_id":criterion,"anchor":{"kind":"position","index":0}}]});
        fake.script(FakeStep::Gated {
            output: output.to_string(),
            started: started.clone(),
            release: release.clone(),
        });
        let link = authenticate(
            &app.pool,
            &RoomKey::new([7; 32]),
            auth.strip_prefix("Interview ").unwrap(),
        )
        .await
        .unwrap();
        let change = async {
            started.notified().await;
            match action {
                "resend" | "cancel" => {
                    ats_core::interviews::room::manage(
                        &app.pool,
                        app.organization,
                        app.unit,
                        app.owner,
                        id,
                        action == "resend",
                    )
                    .await
                    .unwrap();
                }
                "opt_out" => link.opt_out(&app.pool).await.unwrap(),
                "expiry" => {
                    let mut tx = testing::tenant_tx(&app.pool, app.organization).await;
                    testing::execute_plain(&mut tx,&format!("UPDATE interviews SET expires_at=clock_timestamp()-interval '1 second' WHERE organization_id='{}' AND id='{id}'",app.organization)).await;
                    tx.commit().await.unwrap();
                }
                "deadline" => {
                    let mut tx = testing::tenant_tx(&app.pool, app.organization).await;
                    testing::execute_plain(&mut tx,&format!("UPDATE interview_attempts SET started_at=clock_timestamp()-interval '30 minutes', deadline_at=clock_timestamp()-interval '1 second' WHERE organization_id='{}' AND interview_id='{id}'",app.organization)).await;
                    tx.commit().await.unwrap();
                }
                "correction" => {
                    let mut tx = testing::tenant_tx(&app.pool, app.organization).await;
                    let candidate =
                        ats_core::repo::candidates::get(&mut tx, app.unit, link.candidate_id())
                            .await
                            .unwrap()
                            .unwrap();
                    let mut fields = candidate.fields().unwrap();
                    fields.email = Some("other@example.test".to_owned());
                    ats_core::repo::candidates::update_dated(
                        &mut tx,
                        &testing::digest_keys(),
                        app.unit,
                        candidate.id,
                        &fields,
                        None,
                        common::now(),
                    )
                    .await
                    .unwrap();
                    tx.commit().await.unwrap();
                }
                _ => {
                    let purpose = if action == "scoring" {
                        Purpose::AiScoring
                    } else {
                        Purpose::InterviewRecording
                    };
                    testing::ai_feature::append_consent(
                        &app.pool,
                        app.organization,
                        app.unit,
                        link.candidate_id(),
                        purpose,
                        ConsentAction::Withdrawn,
                        1,
                        None,
                        common::now(),
                    )
                    .await;
                }
            }
            release.notify_one();
        };
        let (response, ()) = tokio::time::timeout(std::time::Duration::from_secs(20), async {
            tokio::join!(start_mode(&app, &auth, "official"), change)
        })
        .await
        .unwrap();
        assert_eq!(fake.requests().len(), 1, "{action}");
        if matches!(action, "scoring" | "expiry") {
            assert_eq!(response.status, 201, "{action}: {}", response.text);
            assert!(
                response.json["question"]["text"]
                    .as_str()
                    .unwrap()
                    .contains("Debugging")
            );
            let stored = testing::system_scalar(&app.pool,&format!(
                "SELECT (a.plan IS NOT NULL AND a.plan::text NOT LIKE '%LateCanary%')::text || ':' || i.official_attempts_used::text
                 FROM interview_attempts a JOIN interviews i ON i.organization_id=a.organization_id AND i.id=a.interview_id
                 WHERE a.organization_id='{}' AND a.interview_id='{id}'",app.organization
            )).await.unwrap();
            assert_eq!(stored, "true:1", "{action}");
            let room = planner_request(&app, &auth, "GET", "", serde_json::Value::Null).await;
            assert_eq!(room.json["current_attempt"]["id"], response.json["id"]);
        } else {
            assert!(
                matches!(response.status, 401 | 409),
                "{action}: {}",
                response.text
            );
            let empty = testing::system_scalar(&app.pool,&format!(
                "SELECT (plan IS NULL)::text FROM interview_attempts WHERE organization_id='{}' AND interview_id='{id}'",app.organization
            )).await.unwrap();
            assert_eq!(empty, "true");
        }
    }
}

#[tokio::test]
async fn finalization_selects_the_answered_attempt_and_indexes_only_its_turns() {
    use ats_core::ids::InterviewAttemptId;
    use ats_ee::interviewer::Finish;
    for completed in [false, true] {
        let mut app = common::EnterpriseApp::new().await;
        let (id, auth) = consented_room(&mut app).await;
        let link = authenticate(
            &app.pool,
            &RoomKey::new([7; 32]),
            auth.strip_prefix("Interview ").unwrap(),
        )
        .await
        .unwrap();
        let first = start_mode(&app, &auth, "official").await;
        let attempt = first.json["id"].as_str().unwrap();
        let mut tx = testing::tenant_tx(&app.pool, app.organization).await;
        let org = app.organization;
        let unit = app.unit;
        let count = if completed { 5 } else { 1 };
        testing::execute_plain(&mut tx,&format!(
            "INSERT INTO interview_turns (id,organization_id,business_unit_id,attempt_id,seq,kind,question_id,text,start_ms,end_ms,created_at)
             SELECT gen_random_uuid(),'{org}','{unit}','{attempt}',n+1,'answer',q->>'question_id','CandidateEvidence',n*100,n*100+10,clock_timestamp()
             FROM interview_attempts a CROSS JOIN LATERAL jsonb_array_elements(a.plan) WITH ORDINALITY AS items(q,n)
             WHERE a.organization_id='{org}' AND a.id='{attempt}' AND n <= {count}"
        )).await;
        tx.commit().await.unwrap();
        let attempt_id = InterviewAttemptId::from_uuid(attempt.parse().unwrap());
        if completed {
            let room = link.lock(&app.pool, Some(attempt_id)).await.unwrap();
            room.finish(attempt_id, Finish::Completed).await.unwrap();
            common::assert_problem(
                &start_mode(&app, &auth, "official").await,
                409,
                "interview-state-conflict",
            );
        } else {
            let job = ats_ee::interviewer::AttemptDeadline {
                organization_id: org.as_uuid(),
                business_unit_id: unit.as_uuid(),
                interview_id: id.as_uuid(),
                attempt_id: attempt_id.as_uuid(),
            };
            move_deadline(&app, &job, 31).await;
            assert!(
                ats_ee::interviewer::attempt_deadline(&app.pool, job)
                    .await
                    .unwrap()
            );
            let second = start_mode(&app, &auth, "official").await;
            assert_eq!(second.json["number"], 2);
            assert_eq!(
                end_attempt(&app, &auth, &second.json["id"]).await.status,
                200
            );
        }
        let timing = testing::system_scalar(
            &app.pool,
            &format!(
                "SELECT (completed_at IS NOT NULL)::text || ':' ||
             (duration_ms = (transcript_segments_json->-1->>'end_ms')::int)::text
             FROM interviews WHERE organization_id='{org}' AND id='{id}'"
            ),
        )
        .await
        .unwrap();
        assert_eq!(timing, format!("{completed}:true"));
        let events = testing::system_scalar(&app.pool,&format!(
            "SELECT count(*)::text FROM audit_logs WHERE organization_id='{org}' AND action='interview.completed'"
        )).await.unwrap();
        assert_eq!(events, if completed { "1" } else { "0" });
        let status = testing::system_scalar(&app.pool,&format!(
            "SELECT status || ':' || (transcript_segments_json->1->>'speaker') || ':' ||
             (SELECT count(*)::text FROM interview_transcript_segments s WHERE s.organization_id=i.organization_id AND s.interview_id=i.id)
             FROM interviews i WHERE organization_id='{org}' AND id='{id}'"
        )).await.unwrap();
        assert_eq!(
            status,
            format!(
                "{}:candidate:{}",
                if completed { "completed" } else { "incomplete" },
                count + 1
            )
        );
    }
}

#[tokio::test]
async fn official_planning_replaces_protected_questions_and_excludes_foreign_records() {
    let mut app = common::EnterpriseApp::new().await;
    let (id, auth) = consented_room(&mut app).await;
    let (fake, criterion) = with_planner(&mut app, id).await;
    fake.respond_for(ats_ee::interviewer::question_plan::PURPOSE,serde_json::json!({"questions":[
        {"text":"How old are you?","criterion_id":criterion,"anchor":{"kind":"position","index":0}},
        {"text":"ForeignCanary","criterion_id":Uuid::new_v4(),"anchor":{"kind":"skill","name":"Rust"}}
    ]}));
    let response = start_mode(&app, &auth, "official").await;
    assert_eq!(response.status, 201, "{}", response.text);
    assert!(
        response.json["question"]["text"]
            .as_str()
            .unwrap()
            .contains("Debugging")
    );
    let plan = testing::system_scalar(&app.pool,&format!(
        "SELECT plan::text FROM interview_attempts WHERE organization_id='{}' AND interview_id='{id}'", app.organization
    )).await.unwrap();
    assert!(!plan.contains("ForeignCanary") && !plan.contains("How old"));
    let audit = testing::system_scalar(&app.pool,&format!(
        "SELECT count(*)::text FROM ai_scoring_audit_logs WHERE organization_id='{}' AND feature='interviews.question_plan'",app.organization
    )).await.unwrap();
    assert_eq!(audit, "1");
}

#[tokio::test]
async fn recording_reservation_rechecks_consent_and_revocation_before_attachment() {
    use ats_core::ids::InterviewAttemptId;
    let mut app = common::EnterpriseApp::new().await;
    let (id, auth) = consented_room(&mut app).await;
    let link = authenticate(
        &app.pool,
        &RoomKey::new([7; 32]),
        auth.strip_prefix("Interview ").unwrap(),
    )
    .await
    .unwrap();
    let attempt = start_mode(&app, &auth, "official").await;
    let attempt_id =
        InterviewAttemptId::from_uuid(attempt.json["id"].as_str().unwrap().parse().unwrap());
    let room = link.lock(&app.pool, Some(attempt_id)).await.unwrap();
    assert!(matches!(
        room.reserve_attempt_recording(attempt_id).await,
        Err(Error::StateConflict)
    ));
    assert_eq!(
        end_attempt(&app, &auth, &attempt.json["id"]).await.status,
        200
    );
    let room = link.lock(&app.pool, Some(attempt_id)).await.unwrap();
    let pending = room
        .reserve_attempt_recording(attempt_id)
        .await
        .unwrap()
        .unwrap();
    assert!(
        pending
            .key()
            .as_str()
            .contains(&format!("{id}/attempts/{attempt_id}/recordings/"))
    );
    let mut room = link.lock(&app.pool, Some(attempt_id)).await.unwrap();
    room.recheck_recording(&pending).await.unwrap();
    room.commit().await.unwrap();
    link.opt_out(&app.pool).await.unwrap();
    assert!(matches!(
        link.lock(&app.pool, Some(attempt_id)).await,
        Err(Error::InvalidToken)
    ));
    let cleanup = testing::system_scalar(&app.pool,&format!(
        "SELECT count(*)::text FROM object_deletions WHERE organization_id='{}' AND object_key='{}' AND reason='upload_reconcile'",
        app.organization,pending.key().as_str()
    )).await.unwrap();
    assert_eq!(cleanup, "2");
}

#[tokio::test]
async fn completion_counts_planned_questions_and_waits_for_open_follow_ups() {
    use ats_core::ids::InterviewAttemptId;
    use ats_ee::interviewer::Finish;
    let mut app = common::EnterpriseApp::new().await;
    let (_, auth) = consented_room(&mut app).await;
    let link = authenticate(
        &app.pool,
        &RoomKey::new([7; 32]),
        auth.strip_prefix("Interview ").unwrap(),
    )
    .await
    .unwrap();
    let started = start_mode(&app, &auth, "official").await;
    let attempt = started.json["id"].as_str().unwrap();
    let id = InterviewAttemptId::from_uuid(attempt.parse().unwrap());
    let org = app.organization;
    let unit = app.unit;
    // Appends one turn about the planned question at a one-based position.
    let turn = async |seq: i32, kind: &str, position: i32| {
        let mut tx = testing::tenant_tx(&app.pool, org).await;
        testing::execute_plain(&mut tx, &format!(
            "INSERT INTO interview_turns (id,organization_id,business_unit_id,attempt_id,seq,kind,question_id,text,start_ms,end_ms,created_at)
             SELECT gen_random_uuid(),'{org}','{unit}','{attempt}',{seq},'{kind}',plan->{position}-1->>'question_id','Evidence',0,0,clock_timestamp()
             FROM interview_attempts WHERE organization_id='{org}' AND id='{attempt}'"
        )).await;
        tx.commit().await.unwrap();
    };
    let refused = async |answered: u16| {
        let room = planner_request(&app, &auth, "GET", "", serde_json::Value::Null).await;
        assert_eq!(room.json["current_attempt"]["answered"], answered);
        let room = link.lock(&app.pool, Some(id)).await.unwrap();
        assert!(matches!(
            room.finish(id, Finish::Completed).await,
            Err(Error::StateConflict)
        ));
    };
    for position in 1..=4 {
        turn(position * 2, "answer", position).await;
    }
    turn(9, "follow_up", 4).await;
    turn(10, "answer", 4).await;
    refused(4).await;
    turn(11, "answer", 5).await;
    turn(12, "follow_up", 5).await;
    refused(5).await;
    turn(13, "answer", 5).await;
    let room = link.lock(&app.pool, Some(id)).await.unwrap();
    let done = room.finish(id, Finish::Completed).await.unwrap();
    assert_eq!(done.answered, 5);
}

async fn withdraw_scoring(app: &common::EnterpriseApp, auth: &str) {
    use ats_core::{country_packs::Purpose, privacy::consents::ConsentAction};
    let link = authenticate(
        &app.pool,
        &RoomKey::new([7; 32]),
        auth.strip_prefix("Interview ").unwrap(),
    )
    .await
    .unwrap();
    testing::ai_feature::append_consent(
        &app.pool,
        app.organization,
        app.unit,
        link.candidate_id(),
        Purpose::AiScoring,
        ConsentAction::Withdrawn,
        1,
        None,
        common::now(),
    )
    .await;
}

/// The recording grant stops being active without a withdrawal row.
async fn lapse_recording(app: &common::EnterpriseApp, auth: &str) {
    use ats_core::{country_packs::Purpose, privacy::consents::ConsentAction};
    let link = authenticate(
        &app.pool,
        &RoomKey::new([7; 32]),
        auth.strip_prefix("Interview ").unwrap(),
    )
    .await
    .unwrap();
    testing::ai_feature::append_consent(
        &app.pool,
        app.organization,
        app.unit,
        link.candidate_id(),
        Purpose::InterviewRecording,
        ConsentAction::Granted,
        1,
        Some("2020-01-01T00:00:00Z".parse().unwrap()),
        common::now(),
    )
    .await;
}

/// A second organization with its own interview, criterion and parsed profile.
struct Foreign {
    organization: ats_core::ids::OrganizationId,
    interview: InterviewId,
    job: Uuid,
}

async fn foreign_interview(app: &common::EnterpriseApp) -> Foreign {
    use ats_core::{country_packs::Purpose, privacy::consents::ConsentAction};
    let (org, unit) = testing::create_organization(&app.pool, "other").await;
    let owner = testing::insert_user(
        &app.pool,
        org,
        "owner@other.test",
        ats_core::auth::OrgRole::Owner,
        None,
    )
    .await;
    let candidate = testing::insert_candidate(
        &app.pool,
        org,
        unit,
        owner,
        "Other",
        "other@other.test",
        common::now(),
    )
    .await;
    let fixture =
        pipeline::insert_application(&app.pool, org, unit, candidate, owner, common::now()).await;
    let id = InterviewId::new();
    let (job, application, stage) = (
        fixture.job_id,
        fixture.application_id,
        fixture.interview_stage_id,
    );
    let requirements = serde_json::json!({"criteria":[{"id":Uuid::new_v4(),"weight":100,"name":"ForeignCriterionCanary"}]});
    let mut tx = testing::tenant_tx(&app.pool, org).await;
    testing::execute_plain(&mut tx, &format!(
        "INSERT INTO interviews (id, organization_id, business_unit_id, job_id, application_id, candidate_id,
           stage_id, kind, status, locale, created_by, question_count, created_at, expires_at)
         VALUES ('{id}','{org}','{unit}','{job}','{application}','{candidate}','{stage}',
           'ai_autonomous_voice','invited','en-US','{owner}',5,clock_timestamp(),clock_timestamp() + interval '7 days')"
    )).await;
    testing::execute_plain(&mut tx, &format!(
        "UPDATE jobs SET requirements_json='{requirements}'::jsonb WHERE organization_id='{org}' AND id='{job}'"
    )).await;
    tx.commit().await.unwrap();
    testing::ai_feature::append_consent(
        &app.pool,
        org,
        unit,
        candidate,
        Purpose::InterviewRecording,
        ConsentAction::Granted,
        1,
        None,
        common::now(),
    )
    .await;
    let scoring = testing::ai_feature::append_consent(
        &app.pool,
        org,
        unit,
        candidate,
        Purpose::AiScoring,
        ConsentAction::Granted,
        1,
        None,
        common::now(),
    )
    .await;
    insert_profile(
        app,
        org,
        unit,
        id,
        candidate,
        scoring.id,
        "ForeignSkillCanary",
    )
    .await;
    Foreign {
        organization: org,
        interview: id,
        job,
    }
}

async fn foreign_rows(app: &common::EnterpriseApp, foreign: &Foreign) -> String {
    let (org, job, id) = (foreign.organization, foreign.job, foreign.interview);
    testing::system_scalar(
        &app.pool,
        &format!(
            "SELECT concat_ws('|',
           (SELECT to_jsonb(i)::text FROM interviews i WHERE organization_id='{org}' AND id='{id}'),
           (SELECT requirements_json::text FROM jobs WHERE organization_id='{org}' AND id='{job}'),
           (SELECT jsonb_agg(to_jsonb(p))::text FROM resume_parses p WHERE organization_id='{org}'),
           (SELECT count(*)::text FROM interview_attempts WHERE organization_id='{org}'),
           (SELECT count(*)::text FROM audit_logs WHERE organization_id='{org}'))"
        ),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn sweep_ends_attempts_without_consent_and_continues_past_a_failure() {
    let mut app = common::EnterpriseApp::new().await;
    let (id, auth) = consented_room(&mut app).await;
    let first = start_mode(&app, &auth, "official").await;
    assert_eq!(
        end_attempt(&app, &auth, &first.json["id"]).await.status,
        200
    );
    let second = start_mode(&app, &auth, "official").await;
    let org = app.organization;
    let unit = app.unit;
    let attempt = second.json["id"].as_str().unwrap();
    let mut tx = testing::tenant_tx(&app.pool, org).await;
    testing::execute_plain(&mut tx, &format!(
        "INSERT INTO interview_turns (id,organization_id,business_unit_id,attempt_id,seq,kind,question_id,text,start_ms,end_ms,created_at)
         SELECT gen_random_uuid(),'{org}','{unit}','{attempt}',2,'answer',plan->0->>'question_id','Evidence',0,10,clock_timestamp()
         FROM interview_attempts WHERE organization_id='{org}' AND id='{attempt}'"
    )).await;
    testing::execute_plain(&mut tx, &format!(
        "UPDATE interview_attempts SET started_at=clock_timestamp()-interval '40 minutes',
           deadline_at=clock_timestamp()-interval '1 minute' WHERE organization_id='{org}' AND id='{attempt}'"
    )).await;
    tx.commit().await.unwrap();
    lapse_recording(&app, &auth).await;

    let foreign = foreign_interview(&app).await;
    let token = RoomKey::new([7; 32]).token(foreign.organization, foreign.interview, 1);
    let link = authenticate(&app.pool, &RoomKey::new([7; 32]), &token)
        .await
        .unwrap();
    let other = link
        .lock(&app.pool, None)
        .await
        .unwrap()
        .start_practice()
        .await
        .unwrap();
    let mut tx = testing::tenant_tx(&app.pool, foreign.organization).await;
    testing::execute_plain(&mut tx, &format!(
        "UPDATE interview_attempts SET started_at=clock_timestamp()-interval '4 minutes',
           deadline_at=clock_timestamp()-interval '1 minute' WHERE organization_id='{}' AND id='{}'",
        foreign.organization, other.id
    )).await;
    tx.commit().await.unwrap();

    // The first interview fails on a stored key it cannot read; the other still ends.
    let set_key = async |key: &str, size: &str| {
        let mut tx = testing::tenant_tx(&app.pool, org).await;
        testing::execute_plain(
            &mut tx,
            &format!(
                "UPDATE interview_attempts SET recording_object_key={key}, recording_size_bytes={size}
                 WHERE organization_id='{org}' AND number=1"
            ),
        )
        .await;
        tx.commit().await.unwrap();
    };
    set_key("'/../unreadable'", "1").await;
    assert!(ats_ee::interviewer::expire_sweep(&app.pool).await.is_err());
    let open = testing::system_scalar(
        &app.pool,
        "SELECT string_agg(organization_id::text, ',') FROM interview_attempts WHERE status='in_progress'",
    )
    .await
    .unwrap();
    assert_eq!(open, org.to_string());
    set_key("NULL", "NULL").await;
    assert_eq!(
        ats_ee::interviewer::expire_sweep(&app.pool).await.unwrap(),
        1
    );
    let state = testing::system_scalar(
        &app.pool,
        &format!(
            "SELECT status || ':' || (transcript_segments_json IS NULL)::text || ':' ||
         (SELECT count(*)::text FROM interview_turns WHERE organization_id='{org}') || ':' ||
         (SELECT count(*)::text FROM interview_transcript_segments WHERE organization_id='{org}')
         FROM interviews WHERE organization_id='{org}' AND id='{id}'"
        ),
    )
    .await
    .unwrap();
    assert_eq!(state, "incomplete:true:0:0");
    let open = testing::system_scalar(
        &app.pool,
        "SELECT count(*)::text FROM interview_attempts WHERE status='in_progress'",
    )
    .await
    .unwrap();
    assert_eq!(open, "0");
    let system = testing::system_scalar(&app.pool,
        "SELECT count(*)::text FROM audit_logs WHERE action='interview.attempt_ended' AND actor->>'kind'='system'").await.unwrap();
    assert_eq!(system, "2");
}

#[tokio::test]
async fn candidate_can_end_an_attempt_after_consent_lapses() {
    let mut app = common::EnterpriseApp::new().await;
    let (_, auth) = consented_room(&mut app).await;
    let attempt = start_mode(&app, &auth, "official").await;
    lapse_recording(&app, &auth).await;
    let ended = end_attempt(&app, &auth, &attempt.json["id"]).await;
    assert_eq!(ended.status, 200, "{}", ended.text);
    let events = testing::system_scalar(&app.pool, &format!(
        "SELECT string_agg(action || ':' || (actor->>'kind') || ':' || (details->>'mode') || ':' ||
           (details->>'number') || ':' || COALESCE(details->>'status','-'), ',' ORDER BY action DESC)
         FROM audit_logs WHERE organization_id='{}' AND action LIKE 'interview.attempt%'",
        app.organization
    )).await.unwrap();
    assert_eq!(
        events,
        "interview.attempt_started:candidate:official:1:-,interview.attempt_ended:candidate:official:1:ended_by_candidate"
    );
}

#[tokio::test]
async fn staff_cancel_and_resend_record_the_end_of_the_active_attempt() {
    for resend in [false, true] {
        let mut app = common::EnterpriseApp::new().await;
        let (id, auth) = consented_room(&mut app).await;
        let attempt = start_mode(&app, &auth, "official").await;
        let staff = ats_core::auth::sessions::resolve(
            &app.pool,
            &ats_core::auth::sessions::SessionToken::from_cookie_value(&app.owner_session).unwrap(),
            common::now(),
        )
        .await
        .unwrap()
        .unwrap()
        .1
        .unwrap();
        let operation = if resend {
            StaffOperation::Resend(id)
        } else {
            StaffOperation::Cancel(id)
        };
        service(&app, Some(RoomKey::new([7; 32])))
            .staff(&staff, app.unit, operation)
            .await
            .unwrap();
        assert_eq!(
            ended_entries(&app).await,
            format!(
                "{}:user:official:1:timed_out",
                attempt.json["id"].as_str().unwrap()
            )
        );
    }
}

#[tokio::test]
async fn answer_after_the_deadline_job_is_still_time_over() {
    use ats_core::ids::InterviewAttemptId;
    let mut app = common::EnterpriseApp::new().await;
    let (auth, job) = practice_deadline(&mut app).await;
    move_deadline(&app, &job, 31).await;
    let id = InterviewAttemptId::from_uuid(job.attempt_id);
    assert!(
        ats_ee::interviewer::attempt_deadline(&app.pool, job)
            .await
            .unwrap()
    );
    let link = authenticate(
        &app.pool,
        &RoomKey::new([7; 32]),
        auth.strip_prefix("Interview ").unwrap(),
    )
    .await
    .unwrap();
    let room = link.lock(&app.pool, Some(id)).await.unwrap();
    let now = room.now();
    assert!(matches!(
        room.admit_answer(id, now).await,
        Err(Error::TimeOver)
    ));
}

fn plan_texts(plan: &str) -> std::collections::HashSet<String> {
    let plan: Vec<serde_json::Value> = serde_json::from_str(plan).unwrap();
    assert_eq!(plan.len(), 5);
    assert!(plan.iter().all(|q| q["criterion_id"].is_string()));
    plan.iter()
        .map(|q| q["text"].as_str().unwrap().to_owned())
        .collect()
}

async fn stored_plan(app: &common::EnterpriseApp, id: InterviewId) -> String {
    testing::system_scalar(&app.pool, &format!(
        "SELECT plan::text FROM interview_attempts WHERE organization_id='{}' AND interview_id='{id}'",
        app.organization
    ))
    .await
    .unwrap()
}

#[tokio::test]
async fn fallback_questions_are_distinct_with_and_without_a_planner() {
    use ats_core::ai::{FakeStep, LlmError};
    for planner in [true, false] {
        let mut app = common::EnterpriseApp::new().await;
        let (id, auth) = consented_room(&mut app).await;
        let (fake, _) = with_planner(&mut app, id).await;
        if planner {
            fake.script(FakeStep::Fail(LlmError::AuthenticationFailed));
        } else {
            install(&mut app, RoomKey::new([7; 32]));
        }
        let response = start_mode(&app, &auth, "official").await;
        assert_eq!(response.status, 201, "{}", response.text);
        assert!(
            response.json["question"]["text"]
                .as_str()
                .unwrap()
                .contains("Debugging")
        );
        assert_eq!(plan_texts(&stored_plan(&app, id).await).len(), 5);
    }
}

#[tokio::test]
async fn planning_checks_questions_in_both_languages() {
    for (locale, question, protected) in [
        ("pt-BR", "Are you pregnant?", "pregnant"),
        ("en-US", "Você está grávida?", "grávida"),
    ] {
        let mut app = common::EnterpriseApp::new().await;
        let (id, _) = invitation(&app).await;
        let mut tx = testing::tenant_tx(&app.pool, app.organization).await;
        for sql in [
            format!(
                "UPDATE interviews SET locale='{locale}' WHERE organization_id='{}' AND id='{id}'",
                app.organization
            ),
            format!(
                "UPDATE jobs SET language='{locale}' WHERE organization_id='{}'",
                app.organization
            ),
        ] {
            testing::execute_plain(&mut tx, &sql).await;
        }
        tx.commit().await.unwrap();
        let key = RoomKey::new([7; 32]);
        let auth = format!("Interview {}", key.token(app.organization, id, 1));
        install(&mut app, key);
        let room = planner_request(&app, &auth, "GET", "", serde_json::Value::Null).await;
        let notice = &room.json["notices"]["interview_recording"];
        let grant = planner_request(
            &app,
            &auth,
            "POST",
            "/consent",
            serde_json::json!({
                "notice_version":notice["version"], "notice_sha256":notice["sha256"]
            }),
        )
        .await;
        assert_eq!(grant.status, 200, "{}", grant.text);
        let (fake, criterion) = with_planner(&mut app, id).await;
        fake.respond_for(
            ats_ee::interviewer::question_plan::PURPOSE,
            serde_json::json!({"questions":[
                {"text":question,"criterion_id":criterion,"anchor":{"kind":"criterion"}}
            ]}),
        );
        let response = start_mode(&app, &auth, "official").await;
        assert_eq!(response.status, 201, "{}", response.text);
        let plan = stored_plan(&app, id).await;
        assert!(!plan.contains(protected), "{locale}");
        assert_eq!(plan_texts(&plan).len(), 5, "{locale}");
    }
}

#[test]
fn every_general_question_passes_both_languages_in_every_pack() {
    use ats_core::{
        country_packs::{CountryCode, FieldKind, star_questions},
        jobs::{JobLanguage, guardrail::JobGuardrail},
    };
    let languages = [JobLanguage::EnUs, JobLanguage::PtBr];
    for country in CountryCode::all() {
        for text in ["en-US", "pt-BR"]
            .iter()
            .flat_map(|l| star_questions(l).lines())
        {
            for language in languages {
                let findings =
                    JobGuardrail::check_text(text, country, FieldKind::KnockoutQuestion, language);
                assert!(findings.is_empty(), "{country}: {text}");
            }
        }
    }
}

#[tokio::test]
async fn a_control_character_from_the_provider_falls_back_to_the_fixed_questions() {
    let mut app = common::EnterpriseApp::new().await;
    let (id, auth) = consented_room(&mut app).await;
    let (fake, criterion) = with_planner(&mut app, id).await;
    fake.respond_for(
        ats_ee::interviewer::question_plan::PURPOSE,
        serde_json::json!({"questions":[
            {"text":"NulCanary\u{0}","criterion_id":criterion,"anchor":{"kind":"criterion"}}
        ]}),
    );
    let response = start_mode(&app, &auth, "official").await;
    assert_eq!(response.status, 201, "{}", response.text);
    // The first answer and its one repair attempt.
    assert_eq!(fake.requests().len(), 2);
    let plan = stored_plan(&app, id).await;
    assert!(!plan.contains("NulCanary"));
    assert_eq!(plan_texts(&plan).len(), 5);
}

#[test]
fn the_longest_criterion_question_fits_the_question_limit() {
    let name = "é".repeat(120);
    for locale in ["en-US", "pt-BR"] {
        let text = ats_core::country_packs::criterion_question(locale, &name);
        assert!(text.contains(&name));
        assert!(
            text.chars().count() <= ats_ee::interviewer::question_plan::MAX_QUESTION_CHARS,
            "{locale}"
        );
    }
}

#[derive(Clone, Default)]
struct Logs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn plan_content_stays_out_of_diagnostics_and_foreign_records_stay_out_of_plans() {
    // Global, so that callsites first reached by other tests are still captured.
    let logs = Logs::default();
    let writer = logs.clone();
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .try_init()
        .unwrap();
    let mut app = common::EnterpriseApp::new().await;
    let (id, auth) = consented_room(&mut app).await;
    let candidate = authenticate(
        &app.pool,
        &RoomKey::new([7; 32]),
        auth.strip_prefix("Interview ").unwrap(),
    )
    .await
    .unwrap()
    .candidate_id();
    let scoring = testing::ai_feature::append_consent(
        &app.pool,
        app.organization,
        app.unit,
        candidate,
        ats_core::country_packs::Purpose::AiScoring,
        ats_core::privacy::consents::ConsentAction::Granted,
        1,
        None,
        common::now(),
    )
    .await;
    insert_profile(
        &app,
        app.organization,
        app.unit,
        id,
        candidate,
        scoring.id,
        "SkillAnchorCanary",
    )
    .await;
    let foreign = foreign_interview(&app).await;
    let before = foreign_rows(&app, &foreign).await;
    let (fake, criterion) = with_planner(&mut app, id).await;
    fake.respond_for(ats_ee::interviewer::question_plan::PURPOSE, serde_json::json!({"questions":[
        {"text":"Describe QuestionTextCanary.","criterion_id":criterion,"anchor":{"kind":"skill","name":"SkillAnchorCanary"}}
    ]}));
    // The setup above writes the canaries itself, in SQL that sqlx logs.
    logs.0.lock().unwrap().clear();
    let response = start_mode(&app, &auth, "official").await;
    assert_eq!(response.status, 201, "{}", response.text);
    let plan = stored_plan(&app, id).await;
    // Only what the application logged so far: the assertions below read the canaries.
    let captured = String::from_utf8_lossy(&logs.0.lock().unwrap()).into_owned();
    assert!(plan.contains("QuestionTextCanary") && plan.contains("SkillAnchorCanary"));
    let prompt = &fake.requests()[0].content;
    assert!(!prompt.contains("Foreign") && !plan.contains("Foreign"));
    assert_eq!(before, foreign_rows(&app, &foreign).await);
    let stored = testing::system_scalar(
        &app.pool,
        "SELECT concat_ws('|',
           (SELECT jsonb_agg(to_jsonb(a))::text FROM ai_scoring_audit_logs a),
           (SELECT jsonb_agg(to_jsonb(a))::text FROM audit_logs a),
           (SELECT string_agg(input::text, ',') FROM underway.task))",
    )
    .await
    .unwrap();
    assert!(
        captured.contains("interview_attempts"),
        "the start was not captured"
    );
    for canary in ["QuestionTextCanary", "SkillAnchorCanary"] {
        assert!(!stored.contains(canary), "{canary} stored");
        if let Some(line) = captured.lines().find(|l| l.contains(canary)) {
            panic!(
                "{canary} logged: {}",
                line.chars().take(900).collect::<String>()
            );
        }
    }
}

/// Workers with the Enterprise interviewer installed, as the final wiring installs it.
async fn interview_workers(app: &common::EnterpriseApp) -> ats_workers::Workers {
    let mut settings = ats_workers::WorkerSettings::new(testing::digest_keys());
    settings.interviewer = std::sync::Arc::new(service(app, Some(RoomKey::new([7; 32]))));
    ats_workers::Workers::start_with(app.pool.clone(), settings)
        .await
        .expect("start workers")
}

async fn wait_for(app: &common::EnterpriseApp, sql: &str, expected: &str) {
    let mut last = String::new();
    let reached = tokio::time::timeout(std::time::Duration::from_secs(60), async {
        loop {
            last = testing::system_scalar(&app.pool, sql).await.unwrap();
            if last == expected {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(reached.is_ok(), "{sql}: {last}, expected {expected}");
}

/// Waits until no task of `queue` is left to run.
async fn wait_for_queue(app: &common::EnterpriseApp, queue: &str) {
    let open = format!(
        "SELECT count(*)::text FROM underway.task
         WHERE task_queue_name = '{queue}' AND state <> 'succeeded'"
    );
    wait_for(app, &open, "0").await;
}

async fn execute(app: &common::EnterpriseApp, sql: &str) {
    let mut tx = testing::tenant_tx(&app.pool, app.organization).await;
    testing::execute_plain(&mut tx, sql).await;
    tx.commit().await.unwrap();
}

async fn statuses(app: &common::EnterpriseApp, attempt: uuid::Uuid) -> String {
    testing::system_scalar(
        &app.pool,
        &format!(
            "SELECT i.status || ':' || a.status FROM interviews i JOIN interview_attempts a
             ON a.organization_id = i.organization_id AND a.interview_id = i.id
             WHERE i.organization_id = '{}' AND a.id = '{attempt}'",
            app.organization
        ),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn the_running_worker_ends_an_abandoned_attempt_once_its_grace_is_over() {
    let mut app = common::EnterpriseApp::new().await;
    let (_, job) = practice_deadline(&mut app).await;
    // The grace ends two seconds from now, and the queued job is due: it runs early first.
    move_deadline(&app, &job, 28).await;
    execute(
        &app,
        "UPDATE underway.task SET delay = interval '0'
         WHERE task_queue_name = 'interviews.attempt_deadline'",
    )
    .await;
    let workers = interview_workers(&app).await;
    let status = format!(
        "SELECT status FROM interview_attempts WHERE organization_id = '{}' AND id = '{}'",
        app.organization, job.attempt_id
    );
    wait_for(&app, &status, "timed_out").await;
    wait_for_queue(&app, "interviews.attempt_deadline").await;
    let after_grace = testing::system_scalar(
        &app.pool,
        &format!(
            "SELECT (ended_at >= deadline_at + interval '30 seconds')::text
             FROM interview_attempts WHERE organization_id = '{}' AND id = '{}'",
            app.organization, job.attempt_id
        ),
    )
    .await
    .unwrap();
    assert_eq!(after_grace, "true");

    let entries = ended_entries(&app).await;
    workers
        .interviews()
        .expect("interview jobs")
        .deadline()
        .enqueue(&job)
        .await
        .expect("enqueue");
    wait_for_queue(&app, "interviews.attempt_deadline").await;
    assert_eq!(ended_entries(&app).await, entries);
    workers.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn the_sweep_alone_ends_an_attempt_whose_deadline_job_was_lost() {
    let mut app = common::EnterpriseApp::new().await;
    let (_, job) = practice_deadline(&mut app).await;
    execute(
        &app,
        "DELETE FROM underway.task WHERE task_queue_name = 'interviews.attempt_deadline'",
    )
    .await;
    execute(
        &app,
        &format!(
            "UPDATE interviews SET expires_at = clock_timestamp() - interval '1 second'
             WHERE organization_id = '{}' AND id = '{}'",
            app.organization, job.interview_id
        ),
    )
    .await;
    let (unused, _) = invitation_for(&app, "unused@example.test").await;
    execute(
        &app,
        &format!(
            "UPDATE interviews SET created_at = clock_timestamp() - interval '8 days',
             expires_at = clock_timestamp() - interval '1 second'
             WHERE organization_id = '{}' AND id = '{unused}'",
            app.organization
        ),
    )
    .await;
    let workers = interview_workers(&app).await;
    let schedule = testing::system_scalar(
        &app.pool,
        "SELECT schedule FROM underway.task_schedule
         WHERE task_queue_name = 'interviews.expire_sweep'",
    )
    .await
    .unwrap();
    assert_eq!(schedule, "0 */15 * * * *");
    let sweep = workers.interviews().expect("interview jobs").sweep();
    sweep.enqueue(&Default::default()).await.expect("enqueue");
    wait_for_queue(&app, "interviews.expire_sweep").await;
    let unused_status = format!(
        "SELECT status FROM interviews WHERE organization_id = '{}' AND id = '{unused}'",
        app.organization
    );
    wait_for(&app, &unused_status, "expired").await;
    assert_eq!(
        statuses(&app, job.attempt_id).await,
        "in_progress:in_progress"
    );

    move_deadline(&app, &job, 31).await;
    sweep.enqueue(&Default::default()).await.expect("enqueue");
    wait_for_queue(&app, "interviews.expire_sweep").await;
    assert_eq!(statuses(&app, job.attempt_id).await, "expired:timed_out");
    workers.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn a_failed_opt_out_notice_is_retried_and_a_replay_sends_no_second_email() {
    let mut app = common::EnterpriseApp::new().await;
    let (id, auth) = consented_room(&mut app).await;
    let response = planner_request(&app, &auth, "POST", "/opt-out", serde_json::Value::Null).await;
    assert_eq!(response.status, 200, "{}", response.text);
    let notice = queued_notice(&app, id).await;
    app.email
        .fail_next(ats_core::email::EmailError::Unavailable);

    let workers = interview_workers(&app).await;
    wait_for(
        &app,
        "SELECT count(*)::text FROM underway.task_attempt
         WHERE task_queue_name = 'interviews.opt_out_notice' AND state = 'failed'",
        "1",
    )
    .await;
    assert!(app.email.sent().is_empty());
    workers.shutdown().await.expect("shutdown");

    // The retry waits for its backoff; make it due.
    execute(
        &app,
        "UPDATE underway.task SET delay = interval '0'
         WHERE task_queue_name = 'interviews.opt_out_notice'",
    )
    .await;
    let workers = interview_workers(&app).await;
    wait_for_queue(&app, "interviews.opt_out_notice").await;
    assert_eq!(app.email.sent().len(), 1);

    workers
        .interviews()
        .expect("interview jobs")
        .opt_out_notice()
        .enqueue(&notice)
        .await
        .expect("enqueue");
    wait_for_queue(&app, "interviews.opt_out_notice").await;
    assert_eq!(app.email.sent().len(), 1);
    workers.shutdown().await.expect("shutdown");
}
