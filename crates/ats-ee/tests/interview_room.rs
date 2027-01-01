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
    let auth = format!("Interview {token}");
    let link = authenticate(&app.pool, &key, &auth).await.unwrap();
    assert_eq!(link.interview_id(), id);
    let other = ats_core::ids::OrganizationId::from_uuid(Uuid::new_v4());
    for invalid in [
        String::new(),
        format!("Bearer {token}"),
        format!("Interview {token}="),
        format!("Interview {}", key.token(other, id, 1)),
        format!("Interview {}", key.token(app.organization, id, 2)),
        format!(
            "Interview {}",
            key.token(app.organization, InterviewId::new(), 1)
        ),
        format!(
            "Interview {}",
            RoomKey::new([8; 32]).token(app.organization, id, 1)
        ),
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
    let auth = format!("Interview {}", key.token(app.organization, id, 1));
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
    let auth = format!("Interview {}", key.token(app.organization, id, 1));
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
    let state = testing::system_scalar(&app.pool, &format!("SELECT concat_ws('|', i.status, i.link_version, a.status, a.plan IS NULL AND a.recording_object_key IS NULL,
            NOT EXISTS (SELECT 1 FROM interview_turns WHERE organization_id = '{org}' AND attempt_id = a.id),
            EXISTS (SELECT 1 FROM object_deletions WHERE organization_id = '{org}' AND object_key = '{recording}'))
         FROM interviews i JOIN interview_attempts a ON a.organization_id = i.organization_id AND a.interview_id = i.id
         WHERE i.organization_id = '{org}' AND i.id = '{id}'")).await.unwrap();
    assert_eq!(state, "invited|3|timed_out|t|t|t");
}

use ats_core::extensions::interviewer::{
    AiInterviewer, ConsentInput, Invitation, RoomOperation, RoomResult, StaffOperation, StaffResult,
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

#[tokio::test]
async fn room_invite_consent_and_opt_out() {
    let app = common::EnterpriseApp::new().await;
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
    let provider = service(&app, Some(key));
    assert!(matches!(
        service(&app, None).staff(&staff, app.unit, invite()).await,
        Err(Error::Unavailable)
    ));
    assert!(matches!(
        provider.staff(&staff, app.unit, invite()).await.unwrap(),
        StaffResult::Interview(_)
    ));
    assert!(matches!(
        provider.staff(&staff, app.unit, invite()).await,
        Err(Error::AlreadyOpen(_))
    ));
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
    let ip = "192.0.2.1".parse().unwrap();
    let RoomResult::Open(room) = provider.room(&auth, ip, RoomOperation::Open).await.unwrap()
    else {
        panic!()
    };
    let notice = &room.notices.interview_recording;
    let consent = |version| {
        RoomOperation::Consent(ConsentInput {
            notice_version: version,
            notice_sha256: notice.sha256.clone(),
        })
    };
    assert!(matches!(
        provider.room(&auth, ip, consent(notice.version + 1)).await,
        Err(Error::NoticeChanged)
    ));
    assert!(matches!(
        provider.room(&auth, ip, consent(notice.version)).await,
        Ok(RoomResult::Granted)
    ));
    let link = authenticate(&app.pool, &RoomKey::new([7; 32]), &auth)
        .await
        .unwrap();
    let locked = link.lock(&app.pool, None).await.unwrap();
    locked.require_consent().unwrap();
    locked.commit().await.unwrap();
    assert!(matches!(
        provider.room(&auth, ip, RoomOperation::OptOut).await,
        Ok(RoomResult::OptedOut(_))
    ));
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
    let auth = format!("Interview {}", key.token(app.organization, id, 1));
    let provider = service(&app, Some(key));
    let ip = "192.0.2.1".parse().unwrap();
    for _ in 0..120 {
        assert!(matches!(
            provider.room("invalid", ip, RoomOperation::Open).await,
            Err(Error::InvalidToken)
        ));
    }
    assert!(matches!(
        provider.room(&auth, ip, RoomOperation::Open).await,
        Err(Error::RateLimited(_))
    ));
    for n in 0..600u16 {
        let peer = std::net::Ipv4Addr::new(192, 0, 2, 2 + (n / 120) as u8).into();
        assert!(matches!(
            provider.room(&auth, peer, RoomOperation::Open).await,
            Ok(RoomResult::Open(_))
        ));
    }
    assert!(matches!(
        provider
            .room(&auth, "192.0.2.10".parse().unwrap(), RoomOperation::Open)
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
    let auth = |version| format!("Interview {}", key.token(app.organization, id, version));
    let ip = "192.0.2.4".parse().unwrap();
    for version in [1, 2] {
        if version == 2 {
            provider
                .staff(&staff, app.unit, StaffOperation::Resend(id))
                .await
                .unwrap();
            assert!(matches!(
                provider.room(&auth(1), ip, RoomOperation::Open).await,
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
        assert!(matches!(
            provider.room(&auth(version), ip, RoomOperation::Open).await,
            Ok(RoomResult::Open(_))
        ));
    }
    provider
        .staff(&staff, app.unit, StaffOperation::Cancel(id))
        .await
        .unwrap();
    assert!(matches!(
        provider.room(&auth(2), ip, RoomOperation::Open).await,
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
async fn room_expiry_blocks_starts_and_sweep_revokes_an_idle_link() {
    let app = common::EnterpriseApp::new().await;
    let (id, _) = invitation(&app).await;
    let key = RoomKey::new([7; 32]);
    let auth = format!("Interview {}", key.token(app.organization, id, 1));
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
    let locked = link.lock(&app.pool, None).await.unwrap();
    assert!(matches!(locked.require_start(), Err(Error::StateConflict)));
    locked.commit().await.unwrap();
    assert!(
        ats_ee::interviewer::expire(&app.pool, app.organization, app.unit, id)
            .await
            .unwrap()
    );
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
    let auth = format!("Interview {}", key.token(app.organization, id, 1));
    let link = authenticate(&app.pool, &key, &auth).await.unwrap();
    let (org, unit) = (app.organization, app.unit);
    let active = Uuid::new_v4();
    let mut tx = testing::tenant_tx(&app.pool, org).await;
    for (number, attempt, status, end) in [
        (1, Uuid::new_v4(), "timed_out", "clock_timestamp()"),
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
    let digest = ats_core::testing::TenantDigest::for_tables(
        [
            "applications",
            "stage_transitions",
            "scorecard_submissions",
            "application_fit_evaluations",
        ]
        .map(str::to_owned)
        .to_vec(),
    );
    let before = digest.read(&app.pool).await;
    let provider = service(&app, Some(key));
    let ip = "192.0.2.4".parse().unwrap();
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
        provider.room(&auth, ip, RoomOperation::OptOut).await,
        Ok(RoomResult::OptedOut(_))
    ));
    assert!(matches!(
        link.lock(&app.pool, Some(attempt_id)).await,
        Err(Error::InvalidToken)
    ));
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
    assert_eq!(digest.read(&app.pool).await, before);
}

#[tokio::test]
async fn room_refuses_an_unlicensed_organization_and_a_foreign_attempt() {
    let app = common::EnterpriseApp::new().await;
    let (id, _) = invitation(&app).await;
    let key = RoomKey::new([7; 32]);
    let auth = format!("Interview {}", key.token(app.organization, id, 1));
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
        provider
            .room(&auth, "192.0.2.1".parse().unwrap(), RoomOperation::Open)
            .await,
        Err(Error::Disabled)
    ));
}
