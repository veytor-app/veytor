//! Recorded interviews, using the production consent guard and transcript index.

#[path = "interviews/interview_scorecard_fixture.rs"]
mod interview_scorecard_fixture;

use ats_core::auth::OrgRole;
use ats_core::country_packs::{NoticeLocale, Purpose};
use ats_core::ids::OrganizationId;
use ats_core::ids::{ApplicationId, ConsentId, PipelineStageId};
use ats_core::interviews::transcripts::{self, Access, Error, Upload};
use ats_core::interviews::{Speaker, SpeakerRole, search, webvtt};
use ats_core::privacy::consents::{ConsentAction, ConsentRecord, ConsentSource, NoticeIdentity};
use ats_core::privacy::guard::ConsentError;
use ats_core::{db, repo, testing};
use jiff::Timestamp;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use sqlx::PgPool;

async fn fixture() -> (
    testing::TestDatabase,
    PgPool,
    OrganizationId,
    ats_core::ids::CandidateId,
    Access,
    Upload,
    Timestamp,
    ats_core::ids::JobId,
) {
    let database = testing::TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "recorded-interviews").await;
    let owner = testing::insert_user(&pool, org, "owner@example.test", OrgRole::Owner, None).await;
    let now: Timestamp = "2026-12-01T10:00:00Z".parse().unwrap();
    let candidate = testing::insert_candidate(
        &pool,
        org,
        unit,
        owner,
        "Candidate",
        "person@example.test",
        now,
    )
    .await;
    let fixture =
        testing::pipeline::insert_application(&pool, org, unit, candidate, owner, now).await;
    let access = Access {
        unit,
        user: owner,
        read: true,
        manage: true,
    };
    let upload = Upload {
        application: ApplicationId::from_uuid(fixture.application_id),
        stage: PipelineStageId::from_uuid(fixture.interview_stage_id),
        interviewer: owner,
        cues: webvtt::parse(b"WEBVTT\n\n00:00.000 --> 00:01.000\nAlex: First point\n\n00:01.000 --> 00:02.000\nLee: Second point\n").unwrap(),
    };
    let mut tx = testing::tenant_tx(&pool, org).await;
    repo::privacy_consents::append(
        &mut tx,
        &ConsentRecord {
            id: ConsentId::new(),
            business_unit_id: unit,
            candidate_id: candidate,
            purpose: Purpose::InterviewRecording,
            action: ConsentAction::Granted,
            notice: NoticeIdentity {
                pack: "us".into(),
                version: 1,
                locale: NoticeLocale::EnUs,
                sha256: "0".repeat(64),
            },
            source: ConsentSource::Portal,
            evidence_message_id: Some("person@example.test".into()),
            expires_at: None,
            occurred_at: now,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    (
        database,
        pool,
        org,
        candidate,
        access,
        upload,
        now,
        ats_core::ids::JobId::from_uuid(fixture.job_id),
    )
}

#[tokio::test]
async fn room_consent_round_trips_in_the_existing_ledger() {
    let (_database, pool, org, candidate, access, ..) = fixture().await;
    let mut tx = testing::tenant_tx(&pool, org).await;
    let mut grant = repo::privacy_consents::latest(
        &mut tx,
        access.unit,
        candidate,
        Purpose::InterviewRecording,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(grant.source, ConsentSource::Portal);
    grant.id = ConsentId::new();
    grant.source = ConsentSource::InterviewRoom;
    grant.evidence_message_id = None;
    grant.occurred_at = "2026-12-01T10:01:00Z".parse().unwrap();
    repo::privacy_consents::append(&mut tx, &grant)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let mut tx = testing::tenant_tx(&pool, org).await;
    let stored = repo::privacy_consents::latest(
        &mut tx,
        access.unit,
        candidate,
        Purpose::InterviewRecording,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(stored.id, grant.id);
    assert_eq!(stored.source.as_str(), "interview_room");
    assert_eq!(stored.action, ConsentAction::Granted);
}

#[tokio::test]
async fn room_turn_claims_are_tenant_scoped_and_allow_at_most_three_transcriptions() {
    let (_database, pool, org, _, access, upload, now, _) = fixture().await;
    let mut tx = testing::tenant_tx(&pool, org).await;
    let human = transcripts::create(&mut tx, access, &upload, &|| now)
        .await
        .unwrap();
    let room = uuid::Uuid::new_v4();
    let attempt = uuid::Uuid::new_v4();
    let unit = access.unit;
    testing::execute_plain(
        &mut tx,
        &format!(
            "INSERT INTO interviews (id, organization_id, business_unit_id, job_id, application_id,
            candidate_id, stage_id, kind, status, locale, created_by, question_count, created_at)
         SELECT '{room}', organization_id, business_unit_id, job_id, application_id, candidate_id,
            stage_id, 'ai_autonomous_voice', 'in_progress', locale, created_by, 3, created_at
         FROM interviews WHERE organization_id = '{org}' AND id = '{human}'"
        ),
    )
    .await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "INSERT INTO interview_attempts (id, organization_id, business_unit_id, interview_id, mode,
            number, status, started_at, deadline_at)
         VALUES ('{attempt}', '{org}', '{unit}', '{room}', 'official', 1, 'in_progress',
                 now(), now() + interval '1 hour')"
        ),
    )
    .await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "INSERT INTO interview_turns (id, organization_id, business_unit_id, attempt_id, seq, kind,
            question_id, client_turn_id, text, start_ms, end_ms, created_at, claim_expires_at, claim_count)
         VALUES (gen_random_uuid(), '{org}', '{unit}', '{attempt}', 1, 'answer', 'one',
                 gen_random_uuid(), '', 0, 1, now(), now() + interval '60 seconds', 1)"
        ),
    )
    .await;
    tx.commit().await.unwrap();
    let (other, _) = testing::create_organization(&pool, "other-room").await;
    let mut foreign = testing::tenant_tx(&pool, other).await;
    assert_eq!(
        testing::count_rows(&mut foreign, "interview_turns").await,
        0
    );
    foreign.rollback().await.unwrap();
    let mut tx = testing::tenant_tx(&pool, org).await;
    let retry = "UPDATE interview_turns SET claim_count = claim_count + 1,
                 claim_expires_at = now() + interval '60 seconds'
                 WHERE organization_id = $1 AND attempt_id = $2";
    for _ in 2..=3 {
        assert_eq!(
            testing::try_execute(&mut tx, retry, org.as_uuid(), attempt)
                .await
                .unwrap(),
            1
        );
    }
    let error = testing::try_execute(&mut tx, retry, org.as_uuid(), attempt)
        .await
        .unwrap_err();
    assert!(error.starts_with("23514"), "{error}");
}

#[tokio::test]
async fn interview_tables_require_tenant_isolation_and_preserve_parent_rows() {
    let (_database, pool, ..) = fixture().await;
    let tables = [
        "interviews",
        "interview_transcript_segments",
        "interview_attempts",
        "interview_turns",
        "interview_pending_uploads",
        "interview_syntheses",
    ];
    let protected: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_class c JOIN pg_policy p ON p.polrelid = c.oid
          WHERE c.relname::text = ANY($1) AND c.relrowsecurity AND c.relforcerowsecurity
          AND p.polname = 'tenant_isolation' AND p.polqual IS NOT NULL AND p.polwithcheck IS NOT NULL"
    ).bind(&tables[..]).fetch_one(&pool).await.unwrap();
    assert_eq!(protected, tables.len() as i64);
    let bad_foreign_keys: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_constraint k JOIN pg_class c ON c.oid = k.conrelid
          WHERE c.relname::text = ANY($1) AND k.contype = 'f'
          AND (k.confdeltype = 'c' OR cardinality(k.conkey) < 2)",
    )
    .bind(&tables[..])
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(bad_foreign_keys, 0);
    let index: String = sqlx::query_scalar(
        "SELECT indexdef FROM pg_indexes WHERE indexname = 'interview_attempts_one_in_progress_idx'"
    ).fetch_one(&pool).await.unwrap();
    assert!(index.contains("UNIQUE") && index.contains("in_progress"));
}

#[tokio::test]
async fn pending_uploads_keep_two_exact_cleanup_deadlines_and_attach_only_once() {
    use ats_core::interviews::recording::{self, Recording};
    let (_database, pool, org, candidate, access, upload, now, _) = fixture().await;
    let watched = interview_scorecard_fixture::decision_digest();
    let before = watched.read(&pool).await;
    let mut tx = testing::tenant_tx(&pool, org).await;
    let id = transcripts::create(&mut tx, access, &upload, &|| now)
        .await
        .unwrap();
    let first = recording::reserve(&mut tx, access, id, &|| now)
        .await
        .unwrap();
    let second = recording::reserve(&mut tx, access, id, &|| now)
        .await
        .unwrap();
    assert_ne!(first.key(), second.key());
    tx.commit().await.unwrap();
    let mut tx = testing::tenant_tx(&pool, org).await;
    let file = Recording {
        media_type: "video/mp4",
        size_bytes: 64,
        sha256: [1; 32],
    };
    recording::attach(&mut tx, access, &first, &file, &|| now)
        .await
        .unwrap();
    assert!(matches!(
        recording::attach(&mut tx, access, &second, &file, &|| now).await,
        Err(Error::State)
    ));
    tx.commit().await.unwrap();
    let pending = testing::system_scalar(&pool, "SELECT object_key FROM interview_pending_uploads")
        .await
        .unwrap();
    assert_eq!(pending, second.key().as_str());
    let deadlines = testing::system_scalar(&pool, "SELECT string_agg(extract(epoch FROM due_at-created_at)::bigint::text, ',' ORDER BY due_at) FROM object_deletions").await.unwrap();
    assert_eq!(deadlines, "86400,90000");
    let mut tx = testing::tenant_tx(&pool, org).await;
    assert!(matches!(
        recording::reserve(&mut tx, access, id, &|| now).await,
        Err(Error::State)
    ));
    recording::delete(&mut tx, access, id, now).await.unwrap();
    let replacement = recording::reserve(&mut tx, access, id, &|| now)
        .await
        .unwrap();
    assert_ne!(replacement.key(), first.key());
    let mut withdrawn = repo::privacy_consents::latest(
        &mut tx,
        access.unit,
        candidate,
        Purpose::InterviewRecording,
    )
    .await
    .unwrap()
    .unwrap();
    withdrawn.id = ConsentId::new();
    withdrawn.action = ConsentAction::Withdrawn;
    withdrawn.occurred_at = now.checked_add(jiff::SignedDuration::from_secs(1)).unwrap();
    repo::privacy_consents::append(&mut tx, &withdrawn)
        .await
        .unwrap();
    assert!(matches!(
        recording::attach(&mut tx, access, &replacement, &file, &|| withdrawn
            .occurred_at)
        .await,
        Err(Error::Consent(ConsentError::NoActiveConsent { .. }))
    ));
    let mut renewed = withdrawn.clone();
    renewed.id = ConsentId::new();
    renewed.action = ConsentAction::Granted;
    renewed.occurred_at = withdrawn
        .occurred_at
        .checked_add(jiff::SignedDuration::from_secs(1))
        .unwrap();
    repo::privacy_consents::append(&mut tx, &renewed)
        .await
        .unwrap();
    assert!(matches!(
        recording::attach(&mut tx, access, &replacement, &file, &|| renewed
            .occurred_at)
        .await,
        Err(Error::Consent(ConsentError::NoActiveConsent { .. }))
    ));
    tx.commit().await.unwrap();
    assert_eq!(watched.read(&pool).await, before);
}

#[tokio::test]
async fn withdrawal_queues_an_id_only_purge_that_preserves_later_interviews() {
    use ats_core::interviews::privacy::{PurgeConsent, purge_consent};
    let (_database, pool, org, candidate, access, upload, now, _) = fixture().await;
    let watched = interview_scorecard_fixture::decision_digest();
    let before = watched.read(&pool).await;
    let mut tx = testing::tenant_tx(&pool, org).await;
    let old = transcripts::create(&mut tx, access, &upload, &|| now)
        .await
        .unwrap();
    transcripts::set_roles(
        &mut tx,
        access,
        old,
        &[
            ("Alex", SpeakerRole::Candidate),
            ("Lee", SpeakerRole::Interviewer),
        ],
        &|| now,
    )
    .await
    .unwrap();
    let mut record = repo::privacy_consents::latest(
        &mut tx,
        access.unit,
        candidate,
        Purpose::InterviewRecording,
    )
    .await
    .unwrap()
    .unwrap();
    record.id = ConsentId::new();
    record.action = ConsentAction::Withdrawn;
    record.occurred_at = now.checked_add(jiff::SignedDuration::from_secs(1)).unwrap();
    repo::privacy_consents::append(&mut tx, &record)
        .await
        .unwrap();
    let withdrawal = record.id;
    record.id = ConsentId::new();
    record.action = ConsentAction::Granted;
    record.occurred_at = now.checked_add(jiff::SignedDuration::from_secs(2)).unwrap();
    repo::privacy_consents::append(&mut tx, &record)
        .await
        .unwrap();
    let new = transcripts::create(&mut tx, access, &upload, &|| now)
        .await
        .unwrap();
    assert!(matches!(
        transcripts::get(&mut tx, access, old).await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        transcripts::read(&mut tx, access, old, None).await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        ats_core::interviews::recording::reserve(&mut tx, access, old, &|| now).await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        transcripts::set_roles(
            &mut tx,
            access,
            old,
            &[
                ("Alex", SpeakerRole::Candidate),
                ("Lee", SpeakerRole::Interviewer)
            ],
            &|| now
        )
        .await,
        Err(Error::NotFound)
    ));
    assert_eq!(
        transcripts::list(&mut tx, access, upload.application)
            .await
            .unwrap()
            .len(),
        1
    );
    let _fresh = ats_core::interviews::recording::reserve(&mut tx, access, new, &|| now)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let input: String = sqlx::query_scalar(
        "SELECT (input->'step_input')::text FROM underway.task WHERE task_queue_name = 'interviews.purge_consent'"
    ).fetch_one(&pool).await.unwrap();
    let job: PurgeConsent = serde_json::from_str(&input).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&input).unwrap(),
        serde_json::json!({
            "organization_id": org.as_uuid(), "business_unit_id": access.unit.as_uuid(),
            "candidate_id": candidate.as_uuid(), "withdrawal_id": withdrawal.as_uuid()
        })
    );
    for _ in 0..2 {
        purge_consent(&pool, job, now).await.unwrap();
    }
    let mut tx = testing::tenant_tx(&pool, org).await;
    assert!(matches!(
        transcripts::get(&mut tx, access, old).await,
        Err(Error::NotFound)
    ));
    assert!(transcripts::get(&mut tx, access, new).await.is_ok());
    assert_eq!(
        testing::count_rows(&mut tx, "interview_transcript_segments").await,
        0
    );
    assert_eq!(testing::count_rows(&mut tx, "interviews").await, 2);
    tx.commit().await.unwrap();
    assert_eq!(watched.read(&pool).await, before);
    let rows = testing::system_scalar(
        &pool,
        "SELECT string_agg(i::text, '') FROM interviews i WHERE status = 'purged'",
    )
    .await
    .unwrap();
    for canary in ["Alex", "Lee", "First point", "Second point"] {
        assert!(!rows.contains(canary));
    }
}

#[tokio::test]
async fn search_counts_original_letters_across_combining_marks() {
    let (_database, pool, org, _, access, mut upload, now, _) = fixture().await;
    let tail = "a".repeat(63);
    upload.cues[0].text = format!("é{tail}");
    let mut tx = testing::tenant_tx(&pool, org).await;
    let id = transcripts::create(&mut tx, access, &upload, &|| now)
        .await
        .unwrap();
    transcripts::set_roles(
        &mut tx,
        access,
        id,
        &[
            ("Alex", SpeakerRole::Candidate),
            ("Lee", SpeakerRole::Interviewer),
        ],
        &|| now,
    )
    .await
    .unwrap();
    for prefix in ["é", "e\u{301}"] {
        let word = format!("{prefix}{tail}");
        assert_eq!(
            transcripts::read(&mut tx, access, id, Some(&word))
                .await
                .unwrap()
                .1,
            [1]
        );
        assert!(matches!(
            transcripts::read(&mut tx, access, id, Some(&format!("{word}a"))).await,
            Err(Error::Search(search::Error::TooLong))
        ));
    }
}

#[tokio::test]
async fn inherited_voice_labels_have_bounded_storage_and_keep_their_roles() {
    let (_database, pool, org, _, access, mut upload, now, _) = fixture().await;
    let label = "a".repeat(300 * 1024);
    let mut input = format!("WEBVTT\n\n00:00.000 --> 00:01.000\n<v {label}>First</v>\n");
    input.push_str(&"\n00:01.000 --> 00:02.000\nNext\n".repeat(4999));
    upload.cues = webvtt::parse(input.as_bytes()).unwrap();
    let mut tx = testing::tenant_tx(&pool, org).await;
    let id = transcripts::create(&mut tx, access, &upload, &|| now)
        .await
        .unwrap();
    let pending = transcripts::get(&mut tx, access, id).await.unwrap();
    assert_eq!(pending.speaker_labels.0.len(), 1);
    assert_eq!(pending.speaker_labels.0[0].label, label);
    transcripts::set_roles(
        &mut tx,
        access,
        id,
        &[(&label, SpeakerRole::Candidate)],
        &|| now,
    )
    .await
    .unwrap();
    let (segments, _) = transcripts::read(&mut tx, access, id, None).await.unwrap();
    assert_eq!(segments.len(), 5000);
    assert!(
        segments
            .iter()
            .all(|s| s.speaker == ats_core::interviews::Speaker::Candidate)
    );
}

#[tokio::test]
async fn consent_and_role_changes_guard_the_transcript_and_its_search_index() {
    let (_database, pool, org, recorded_candidate, access, upload, now, _) = fixture().await;
    let mut tx = testing::tenant_tx(&pool, org).await;
    let candidate = testing::insert_candidate(
        &pool,
        org,
        access.unit,
        access.user,
        "Candidate",
        "other@example.test",
        now,
    )
    .await;
    let other =
        testing::pipeline::insert_application(&pool, org, access.unit, candidate, access.user, now)
            .await;
    let unconsented = Upload {
        application: ApplicationId::from_uuid(other.application_id),
        stage: PipelineStageId::from_uuid(other.interview_stage_id),
        interviewer: access.user,
        cues: upload.cues.clone(),
    };
    assert!(matches!(
        transcripts::create(&mut tx, access, &unconsented, &|| now).await,
        Err(Error::Consent(ConsentError::NoActiveConsent {
            purpose: Purpose::InterviewRecording
        }))
    ));
    tx.rollback().await.unwrap();
    let unchanged = interview_scorecard_fixture::decision_digest();
    let before = unchanged.read(&pool).await;
    let mut tx = testing::tenant_tx(&pool, org).await;
    assert_eq!(testing::count_rows(&mut tx, "interviews").await, 0);
    let id = transcripts::create(&mut tx, access, &upload, &|| now)
        .await
        .unwrap();
    let pending = transcripts::get(&mut tx, access, id).await.unwrap();
    assert_eq!(
        pending.status.0,
        ats_core::interviews::InterviewStatus::AwaitingSpeakers
    );
    assert_eq!(pending.speaker_labels.0[0].label, "Alex");
    assert_eq!(pending.speaker_labels.0[1].label, "Lee");
    assert!(
        pending
            .speaker_labels
            .0
            .iter()
            .all(|label| label.role.is_none())
    );
    assert_eq!(
        transcripts::list(&mut tx, access, upload.application)
            .await
            .unwrap()
            .len(),
        1
    );
    tx.commit().await.unwrap();
    for (first, second) in [
        (SpeakerRole::Candidate, SpeakerRole::Interviewer),
        (SpeakerRole::Interviewer, SpeakerRole::Candidate),
    ] {
        let mut tx = testing::tenant_tx(&pool, org).await;
        transcripts::set_roles(
            &mut tx,
            access,
            id,
            &[("Alex", first), ("Lee", second)],
            &|| now,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let mut tx = testing::tenant_tx(&pool, org).await;
        let (segments, matches) = transcripts::read(&mut tx, access, id, Some("POINT first"))
            .await
            .unwrap();
        let current = transcripts::get(&mut tx, access, id).await.unwrap();
        assert_eq!(current.speaker_labels.0[0].role, Some(first));
        assert_eq!(current.speaker_labels.0[1].role, Some(second));
        assert_eq!(segments[0].speaker, Speaker::from(first));
        assert_eq!(segments[1].speaker, Speaker::from(second));
        assert_eq!(
            matches,
            search::linear_matches(&segments, "POINT first").unwrap()
        );
        assert_eq!(matches, [1]);
        let indexed = testing::system_scalar(
            &pool,
            &format!(
            "SELECT string_agg(speaker, ',' ORDER BY segment_id) FROM interview_transcript_segments
             WHERE organization_id = '{org}' AND interview_id = '{id}'"
        ),
        )
        .await
        .unwrap();
        assert_eq!(
            indexed,
            if first == SpeakerRole::Candidate {
                "candidate,interviewer"
            } else {
                "interviewer,candidate"
            }
        );
        assert_eq!(
            testing::count_rows(&mut tx, "interview_transcript_segments").await,
            2
        );
        tx.commit().await.unwrap();
    }
    assert_eq!(unchanged.read(&pool).await, before);
    let provider = ats_core::privacy::registry::PROVIDERS
        .iter()
        .find(|provider| provider.tables().contains(&"interviews"))
        .unwrap();
    let mut tx = testing::tenant_tx(&pool, org).await;
    let reference = ats_core::privacy::registry::CandidateRef {
        business_unit_id: access.unit,
        candidate_id: recorded_candidate,
        at: now,
    };
    provider
        .erase(&mut tx, &reference, &Default::default())
        .await
        .unwrap();
    assert_eq!(
        testing::count_rows(&mut tx, "interview_transcript_segments").await,
        0
    );
    assert_eq!(testing::count_rows(&mut tx, "interviews").await, 1);
    assert!(matches!(
        transcripts::get(&mut tx, access, id).await,
        Err(Error::NotFound)
    ));
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn removal_revokes_the_uploaders_access_but_not_unit_readers() {
    let (_database, pool, org, _, access, upload, now, job) = fixture().await;
    let panelist = Access {
        read: false,
        manage: false,
        ..access
    };
    let mut tx = testing::tenant_tx(&pool, org).await;
    assert!(matches!(
        transcripts::create(&mut tx, panelist, &upload, &|| now).await,
        Err(Error::Forbidden)
    ));
    tx.rollback().await.unwrap();
    let mut tx = interview_scorecard_fixture::request(&pool, org, job, access, &upload, now).await;
    let other =
        testing::insert_user(&pool, org, "another@example.test", OrgRole::Owner, None).await;
    let wrong_name = Upload {
        interviewer: other,
        cues: upload.cues.clone(),
        ..upload
    };
    assert!(matches!(
        transcripts::create(&mut tx, panelist, &wrong_name, &|| now).await,
        Err(Error::Forbidden)
    ));
    let other_stage = testing::system_scalar(&pool, &format!(
        "SELECT id::text FROM pipeline_stages WHERE organization_id = '{org}' AND job_id = '{job}' AND default_key = 'applied'"
    )).await.unwrap();
    let wrong_stage = Upload {
        stage: PipelineStageId::from_uuid(other_stage.parse().unwrap()),
        cues: upload.cues.clone(),
        ..upload
    };
    assert!(matches!(
        transcripts::create(&mut tx, panelist, &wrong_stage, &|| now).await,
        Err(Error::Forbidden)
    ));
    let id = transcripts::create(&mut tx, panelist, &upload, &|| now)
        .await
        .unwrap();
    let roles = [
        ("Alex", SpeakerRole::Candidate),
        ("Lee", SpeakerRole::Interviewer),
    ];
    transcripts::set_roles(&mut tx, panelist, id, &roles, &|| now)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = testing::tenant_tx(&pool, org).await;
    interview_scorecard_fixture::remove(&mut tx, access, &upload, now).await;
    tx.commit().await.unwrap();
    let before = testing::tenant_digest(&pool).await;
    let mut tx = testing::tenant_tx(&pool, org).await;
    assert!(matches!(
        transcripts::create(&mut tx, panelist, &upload, &|| now).await,
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        ats_core::interviews::recording::reserve(&mut tx, panelist, id, &|| now).await,
        Err(Error::Forbidden)
    ));
    tx.commit().await.unwrap();
    assert_eq!(testing::tenant_digest(&pool).await, before);
    let mut tx = testing::tenant_tx(&pool, org).await;
    assert!(matches!(
        transcripts::read(&mut tx, panelist, id, None).await,
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        transcripts::set_roles(&mut tx, panelist, id, &roles, &|| now).await,
        Err(Error::Forbidden)
    ));
    let reader = Access {
        read: true,
        ..panelist
    };
    assert_eq!(
        transcripts::read(&mut tx, reader, id, None)
            .await
            .unwrap()
            .0
            .len(),
        2
    );
    let stranger = Access {
        user: ats_core::ids::UserId::new(),
        ..panelist
    };
    assert!(matches!(
        transcripts::get(&mut tx, stranger, id).await,
        Err(Error::NotFound)
    ));
    let (foreign, unit) = testing::create_organization(&pool, "foreign-interviews").await;
    let mut other = testing::tenant_tx(&pool, foreign).await;
    assert!(matches!(
        transcripts::get(&mut other, Access { unit, ..access }, id).await,
        Err(Error::NotFound)
    ));
}

#[test]
fn postgres_search_matches_the_linear_reference() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (_database, pool, org, _, access, upload, now, _) = runtime.block_on(fixture());
    let word = prop::sample::select(vec![
        "resume",
        "RÉSUMÉ",
        "re\u{301}sume\u{301}",
        "code",
        "C++",
        "42",
        "42nd",
        "full-stack",
        "stack",
        "SQL",
    ]);
    let text = prop::collection::vec(
        (
            word.clone(),
            prop::sample::select(vec![" ", ",", "-", "!", "."]),
        ),
        1..9,
    )
    .prop_map(|parts| {
        parts
            .into_iter()
            .map(|(word, separator)| format!("{word}{separator}"))
            .collect::<String>()
    });
    let query = prop::collection::vec(prop_oneof![word, Just("absent")], 1..5)
        .prop_map(|words| words.join(" "));
    let mut runner = TestRunner::new(Config {
        cases: 64,
        ..Config::default()
    });
    runner
        .run(
            &(prop::collection::vec(text, 1..20), query),
            |(texts, query)| {
                runtime.block_on(async {
                    let mut tx = testing::tenant_tx(&pool, org).await;
                    let generated = Upload {
                        cues: texts
                            .iter()
                            .enumerate()
                            .map(|(index, text)| webvtt::Cue {
                                start_ms: index as u32,
                                end_ms: index as u32 + 1,
                                label: Some("Alex".into()),
                                text: text.clone(),
                            })
                            .collect(),
                        ..upload
                    };
                    let id = transcripts::create(&mut tx, access, &generated, &|| now)
                        .await
                        .unwrap();
                    transcripts::set_roles(
                        &mut tx,
                        access,
                        id,
                        &[("Alex", SpeakerRole::Candidate)],
                        &|| now,
                    )
                    .await
                    .unwrap();
                    let (segments, matches) = transcripts::read(&mut tx, access, id, Some(&query))
                        .await
                        .unwrap();
                    tx.rollback().await.unwrap();
                    prop_assert_eq!(matches, search::linear_matches(&segments, &query).unwrap());
                    Ok(())
                })
            },
        )
        .unwrap();
    runtime.block_on(pool.close());
}

#[tokio::test]
async fn synthesis_enqueue_is_transactional_and_role_correction_replaces_pending_work() {
    use ats_core::interviews::synthesis::enqueue;
    use ats_core::jobs::drafts::AttributeInput;
    use ats_core::scorecards::templates;

    let (_db, pool, org, _, access, upload, now, job) = fixture().await;
    let mut tx = testing::tenant_tx(&pool, org).await;
    templates::put(
        &mut tx,
        access.unit,
        job,
        upload.stage,
        vec![AttributeInput {
            id: None,
            name: "Design".into(),
            description: String::new(),
            criterion_id: None,
        }],
        now,
    )
    .await
    .unwrap();
    let id = transcripts::create(&mut tx, access, &upload, &|| now)
        .await
        .unwrap();
    let roles = [
        ("Alex", SpeakerRole::Candidate),
        ("Lee", SpeakerRole::Interviewer),
    ];
    transcripts::set_roles(&mut tx, access, id, &roles, &|| now)
        .await
        .unwrap();
    let first = enqueue(&mut tx, access.unit, id, &|| now)
        .await
        .unwrap()
        .unwrap();
    let repeated = enqueue(&mut tx, access.unit, id, &|| now)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first, repeated);
    let corrected = [
        ("Alex", SpeakerRole::Interviewer),
        ("Lee", SpeakerRole::Candidate),
    ];
    transcripts::set_roles(&mut tx, access, id, &corrected, &|| now)
        .await
        .unwrap();
    let next = enqueue(&mut tx, access.unit, id, &|| now)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(first, next);
    assert_eq!(testing::count_rows(&mut tx, "interview_syntheses").await, 1);
    tx.rollback().await.unwrap();
    let mut tx = testing::tenant_tx(&pool, org).await;
    assert_eq!(testing::count_rows(&mut tx, "interview_syntheses").await, 0);
    assert_eq!(testing::system_scalar(&pool, "SELECT count(*)::text FROM underway.task WHERE task_queue_name = 'interviews.synthesize'").await.as_deref(), Some("0"));
}

proptest! {
    #[test]
    fn synthesis_citations_reference_only_exact_candidate_text(
        transcript in prop::collection::vec((0u8..4, "[a-zéã \t]{1,30}"), 1..=200),
        samples in prop::collection::vec((any::<usize>(), 0u8..6), 1..=5),
    ) {
        use ats_core::interviews::{Segment, synthesis::{Answer, validate}};
        let speakers = [Speaker::Candidate, Speaker::Interviewer, Speaker::InterviewerAi, Speaker::Other];
        let segments: Vec<_> = transcript.iter().enumerate().map(|(i,(speaker, text))| Segment {
            segment_id: i as u32 + 1, speaker: speakers[*speaker as usize],
            start_ms: i as u32 * 100, end_ms: i as u32 * 100 + 90, text: format!("a  {text} b"),
        }).collect();
        let id = uuid::Uuid::new_v4();
        let mut evidence = Vec::new();
        let mut expected = Vec::new();
        for (index, mode) in samples {
            let segment = &segments[index % segments.len()];
            let mut number = i64::from(segment.segment_id);
            let quote = match mode {
                0 => {number = -1; segment.text.clone()},
                1 => {number = 201; segment.text.clone()},
                2 => "invented".into(),
                3 => segments[(index % segments.len() + 1) % segments.len()].text.clone(),
                4 => segment.text.replace("  ", "\t"),
                _ => segment.text.clone(),
            };
            if number > 0 && number <= 200 && segment.speaker == Speaker::Candidate
                && quote.split_whitespace().eq(segment.text.split_whitespace()) {
                expected.push(serde_json::json!({"segment_id":number, "quote":segment.text,
                    "start_ms":segment.start_ms, "end_ms":segment.end_ms}));
            }
            evidence.push(serde_json::json!({"statement":"Example","polarity":"supporting",
                "citations":[{"segment_id":number,"quote":quote}]}));
        }
        let answer = serde_json::json!({"attributes":[{"attribute_id":id,"evidence":evidence,"suggested_rating":"yes"}]});
        let answer: Answer = serde_json::from_value(answer).unwrap();
        let (items,dropped) = validate(&[id], &segments, &answer);
        prop_assert_eq!(dropped as usize, evidence.len()-expected.len());
        prop_assert_eq!(items[0].suggested_rating.is_none(), expected.is_empty());
        let citations: Vec<_> = items[0].evidence.iter().map(|item| serde_json::to_value(&item.citations[0]).unwrap()).collect();
        prop_assert_eq!(citations,expected);
        prop_assert_eq!(serde_json::to_value(items).unwrap(),serde_json::to_value(validate(&[id], &segments, &answer).0).unwrap());
    }
}
#[tokio::test]
async fn synthesis_worker_discards_stale_results_and_never_revives_withdrawn_content() {
    use ats_core::ai::{
        ManualClock,
        fake::{FakeProvider, FakeStep},
    };
    use ats_core::interviews::synthesis::{self, Input, SynthesisStatus};
    use ats_core::jobs::drafts::AttributeInput;
    use ats_core::scorecards::templates;
    use ats_core::testing::ai_feature::{append_consent, fake_gateway};
    use std::sync::Arc;
    use tokio::sync::Notify;
    let (_db, pool, org, candidate, access, upload, now, job) = fixture().await;
    let mut tx = testing::tenant_tx(&pool, org).await;
    let attribute = uuid::Uuid::from_u128(0x00000000_0000_4000_8000_000000000010);
    templates::put(
        &mut tx,
        access.unit,
        job,
        upload.stage,
        vec![AttributeInput {
            id: Some(attribute),
            name: "Design".into(),
            description: String::new(),
            criterion_id: None,
        }],
        now,
    )
    .await
    .unwrap();
    let upload = Upload {
        cues: webvtt::parse(b"WEBVTT\n\n00:00.000 --> 00:01.000\nAlex: First point PrivateCanary923\n\n00:01.000 --> 00:02.000\nLee: Second point\n").unwrap(),
        ..upload
    };
    let id = transcripts::create(&mut tx, access, &upload, &|| now)
        .await
        .unwrap();
    let roles = [
        ("Alex", SpeakerRole::Candidate),
        ("Lee", SpeakerRole::Interviewer),
    ];
    transcripts::set_roles(&mut tx, access, id, &roles, &|| now)
        .await
        .unwrap();
    let first = synthesis::request(&mut tx, access, id, &|| now)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let decisions = interview_scorecard_fixture::decision_digest();
    let before = decisions.read(&pool).await;
    let fake = Arc::new(FakeProvider::new());
    let clock = Arc::new(
        ManualClock::new(now).holding(ats_core::ai::GatewaySettings::default().request_timeout),
    );
    let gateway = fake_gateway(fake.clone(), clock.clone()).with_authorization_pool(pool.clone());
    let input = |synthesis_id| Input {
        organization_id: org.as_uuid(),
        business_unit_id: access.unit.as_uuid(),
        interview_id: id.as_uuid(),
        synthesis_id,
    };
    let answer = serde_json::json!({"attributes":[{"attribute_id":attribute,"suggested_rating":"yes","evidence":[
        {"statement":"StatementCanary923","polarity":"supporting","citations":[{"segment_id":1,"quote":"First  point PrivateCanary923"}]},
        {"statement":"Wrong speaker","polarity":"supporting","citations":[{"segment_id":2,"quote":"Second point"}]},
        {"statement":"Missing","polarity":"supporting","citations":[{"segment_id":3,"quote":"First point"}]},
        {"statement":"Invented","polarity":"supporting","citations":[{"segment_id":1,"quote":"Invented"}]}
    ]}]});
    synthesis::register_fixtures(&fake);
    fake.script(FakeStep::Respond(answer.to_string()));
    synthesis::run(&pool, &gateway, clock.as_ref(), input(first))
        .await
        .unwrap();
    let mut tx = testing::tenant_tx(&pool, org).await;
    let draft = synthesis::read(&mut tx, access, id).await.unwrap().unwrap();
    assert!(matches!(draft.status, SynthesisStatus::Completed));
    assert_eq!(draft.dropped_items, 3);
    assert_eq!(
        draft.items.unwrap()[0].evidence[0].citations[0].quote,
        "First point PrivateCanary923"
    );
    let page =
        ats_core::privacy::ai_audit::for_candidate(&mut tx, access.unit, candidate, None, 10)
            .await
            .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].feature, synthesis::PURPOSE);
    for sql in [
        "SELECT jsonb_agg(to_jsonb(a))::text FROM ai_scoring_audit_logs a",
        "SELECT jsonb_agg(to_jsonb(a))::text FROM audit_logs a",
        "SELECT jsonb_agg(input)::text FROM underway.task WHERE task_queue_name = 'interviews.synthesize'",
    ] {
        let data = testing::system_scalar(&pool, sql).await.unwrap();
        assert!(!data.contains("Canary923"));
    }
    let payload = testing::system_scalar(&pool, "SELECT outcome FROM ai_audit_payloads")
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&payload).unwrap(),
        serde_json::json!({
            "items":[{"attribute_id":attribute,"suggested_rating":"yes","evidence":[{"polarity":"supporting",
            "citations":[{"segment_id":1,"start_ms":0,"end_ms":1000}]}]}],"dropped_items":3,"truncated":false
        })
    );
    let mut forbidden = answer.clone();
    forbidden["attributes"][0]["tone"] = serde_json::json!("calm");
    assert!(serde_json::from_value::<synthesis::Answer>(forbidden.clone()).is_err());
    let schema = ats_core::ai::JsonSchema::new(fake.requests()[0].schema.clone()).unwrap();
    assert!(!schema.is_valid(&forbidden));
    let unknown = uuid::Uuid::new_v4();
    let mut mixed = answer.clone();
    mixed["attributes"][0]["attribute_id"] = serde_json::json!(unknown);
    let mixed: synthesis::Answer = serde_json::from_value(mixed).unwrap();
    let (empty, dropped) = synthesis::validate(&[attribute], &[], &mixed);
    assert_eq!(dropped, 4);
    assert!(empty[0].suggested_rating.is_none());
    assert!(empty[0].evidence.is_empty());
    let foreign = testing::create_organization(&pool, "foreign-draft").await;
    let mut other = testing::tenant_tx(&pool, foreign.0).await;
    let cross = Access {
        unit: foreign.1,
        ..access
    };
    assert!(matches!(
        synthesis::read(&mut other, cross, id).await,
        Err(Error::NotFound)
    ));
    other.commit().await.unwrap();
    let next = synthesis::request(&mut tx, access, id, &|| now)
        .await
        .unwrap();
    assert_ne!(first, next);
    tx.commit().await.unwrap();
    synthesis::run(&pool, &gateway, clock.as_ref(), input(first))
        .await
        .unwrap();
    assert_eq!(fake.requests().len(), 1);
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    fake.script(FakeStep::Gated {
        output: answer.to_string(),
        started: started.clone(),
        release: release.clone(),
    });
    let (result, ()) = tokio::join!(
        synthesis::run(&pool, &gateway, clock.as_ref(), input(next)),
        async {
            started.notified().await;
            clock.set(now + jiff::Span::new().seconds(30));
            synthesis::run(&pool, &gateway, clock.as_ref(), input(next))
                .await
                .unwrap();
            assert_eq!(fake.requests().len(), 2);
            let mut tx = testing::tenant_tx(&pool, org).await;
            assert_eq!(
                synthesis::request(&mut tx, access, id, &|| now)
                    .await
                    .unwrap(),
                next
            );
            tx.commit().await.unwrap();
            let task = testing::system_scalar(&pool, "SELECT input::text FROM underway.task WHERE task_queue_name = 'interviews.synthesize' AND delay = interval '16 minutes' ORDER BY created_at DESC LIMIT 1").await.unwrap();
            assert!(task.contains(&next.to_string()));
            clock.set(now + jiff::Span::new().minutes(15));
            synthesis::run(&pool, &gateway, clock.as_ref(), input(next))
                .await
                .unwrap();
            let mut tx = testing::tenant_tx(&pool, org).await;
            let expired = synthesis::read(&mut tx, access, id).await.unwrap().unwrap();
            assert!(matches!(expired.status, SynthesisStatus::Failed));
            assert!(expired.items.is_none());
            tx.commit().await.unwrap();
            release.notify_one();
        }
    );
    result.unwrap();
    assert_eq!(fake.requests().len(), 2);
    let mut tx = testing::tenant_tx(&pool, org).await;
    let retry = synthesis::request(&mut tx, access, id, &|| now)
        .await
        .unwrap();
    assert_ne!(retry, next);
    tx.commit().await.unwrap();
    synthesis::run(&pool, &gateway, clock.as_ref(), input(next))
        .await
        .unwrap();
    fake.script(FakeStep::Respond(answer.to_string()));
    synthesis::run(&pool, &gateway, clock.as_ref(), input(retry))
        .await
        .unwrap();
    let mut tx = testing::tenant_tx(&pool, org).await;
    let draft = synthesis::read(&mut tx, access, id).await.unwrap().unwrap();
    assert_eq!(draft.id, retry);
    assert!(matches!(draft.status, SynthesisStatus::Completed));
    let next = synthesis::request(&mut tx, access, id, &|| now)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    fake.script(FakeStep::Gated {
        output: answer.to_string(),
        started: started.clone(),
        release: release.clone(),
    });
    let (result, corrected) = tokio::join!(
        synthesis::run(&pool, &gateway, clock.as_ref(), input(next)),
        async {
            started.notified().await;
            let mut tx = testing::tenant_tx(&pool, org).await;
            transcripts::set_roles(&mut tx, access, id, &roles, &|| now)
                .await
                .unwrap();
            let corrected = synthesis::request(&mut tx, access, id, &|| now)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            release.notify_one();
            corrected
        }
    );
    result.unwrap();
    let mut tx = testing::tenant_tx(&pool, org).await;
    let draft = synthesis::read(&mut tx, access, id).await.unwrap().unwrap();
    assert_eq!(
        fake.requests().len(),
        4,
        "one dispatch per draft before withdrawal"
    );
    assert_eq!(draft.id, corrected);
    assert!(draft.items.is_none());
    tx.commit().await.unwrap();
    fake.script(FakeStep::Gated {
        output: answer.to_string(),
        started: started.clone(),
        release: release.clone(),
    });
    let (result, ()) = tokio::join!(
        synthesis::run(&pool, &gateway, clock.as_ref(), input(corrected)),
        async {
            started.notified().await;
            for (seconds, action) in [(1, ConsentAction::Withdrawn), (2, ConsentAction::Granted)] {
                append_consent(
                    &pool,
                    org,
                    access.unit,
                    candidate,
                    Purpose::InterviewRecording,
                    action,
                    1,
                    None,
                    now + jiff::Span::new().seconds(seconds),
                )
                .await;
            }
            clock.set(now + jiff::Span::new().minutes(15).seconds(3));
            release.notify_one();
        }
    );
    result.unwrap();
    assert_eq!(fake.requests().len(), 5, "one dispatch during withdrawal");
    synthesis::run(&pool, &gateway, clock.as_ref(), input(corrected))
        .await
        .unwrap();
    assert_eq!(fake.requests().len(), 5);
    let mut tx = testing::tenant_tx(&pool, org).await;
    assert!(matches!(
        synthesis::read(&mut tx, access, id).await,
        Err(Error::NotFound)
    ));
    tx.commit().await.unwrap();
    assert_eq!(before, decisions.read(&pool).await);
    let status = testing::system_scalar(&pool, "SELECT status FROM interview_syntheses").await;
    assert_eq!(status.as_deref(), Some("discarded_consent_changed"));
    // The discarded call was billed, so its record names the usage.
    let billed = testing::system_scalar(
        &pool,
        "SELECT jsonb_array_length(details->'usage_record_ids')::text FROM audit_logs
         WHERE action = 'ai.discarded_consent_changed'",
    )
    .await;
    assert_eq!(billed.as_deref(), Some("1"));
    assert_eq!(
        testing::system_scalar(&pool, "SELECT count(*)::text FROM ai_scoring_audit_logs")
            .await
            .as_deref(),
        Some("2")
    );
}

/// One draft requested on a transcript with one candidate segment, and an
/// answer that is valid but for the attribute ID the caller puts in it.
async fn synthesis_with_badly_typed_answer(bad_answers: usize) {
    use ats_core::ai::{
        ManualClock,
        fake::{FakeProvider, FakeStep},
    };
    use ats_core::interviews::synthesis::{self, Input, SynthesisStatus};
    use ats_core::jobs::drafts::AttributeInput;
    use ats_core::scorecards::templates;
    use ats_core::testing::ai_feature::fake_gateway;
    use std::sync::Arc;
    let (_db, pool, org, _candidate, access, upload, now, job) = fixture().await;
    let mut tx = testing::tenant_tx(&pool, org).await;
    let attribute = uuid::Uuid::new_v4();
    templates::put(
        &mut tx,
        access.unit,
        job,
        upload.stage,
        vec![AttributeInput {
            id: Some(attribute),
            name: "Design".into(),
            description: String::new(),
            criterion_id: None,
        }],
        now,
    )
    .await
    .unwrap();
    let upload = Upload {
        cues: webvtt::parse(b"WEBVTT\n\n00:00.000 --> 00:01.000\nAlex: First point\n").unwrap(),
        ..upload
    };
    let id = transcripts::create(&mut tx, access, &upload, &|| now)
        .await
        .unwrap();
    transcripts::set_roles(
        &mut tx,
        access,
        id,
        &[("Alex", SpeakerRole::Candidate)],
        &|| now,
    )
    .await
    .unwrap();
    let first = synthesis::request(&mut tx, access, id, &|| now)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let answer = |attribute_id: &str| {
        serde_json::json!({"attributes":[{"attribute_id":attribute_id,"suggested_rating":"yes",
            "evidence":[{"statement":"Example","polarity":"supporting",
                "citations":[{"segment_id":1,"quote":"First point"}]}]}]})
        .to_string()
    };
    let fake = Arc::new(FakeProvider::new());
    for _ in 0..bad_answers {
        fake.script(FakeStep::Respond(answer("communication")));
    }
    fake.script(FakeStep::Respond(answer(&attribute.to_string())));
    let clock = Arc::new(
        ManualClock::new(now).holding(ats_core::ai::GatewaySettings::default().request_timeout),
    );
    let gateway = fake_gateway(fake.clone(), clock.clone()).with_authorization_pool(pool.clone());
    synthesis::run(
        &pool,
        &gateway,
        clock.as_ref(),
        Input {
            organization_id: org.as_uuid(),
            business_unit_id: access.unit.as_uuid(),
            interview_id: id.as_uuid(),
            synthesis_id: first,
        },
    )
    .await
    .unwrap();
    assert_eq!(fake.requests().len(), 2, "one answer and one repair");
    let mut tx = testing::tenant_tx(&pool, org).await;
    let draft = synthesis::read(&mut tx, access, id).await.unwrap().unwrap();
    let audits = testing::count_rows(&mut tx, "ai_scoring_audit_logs").await;
    // A failed draft still records that the candidate's speech went to the provider.
    let failed = testing::system_scalar(
        &pool,
        "SELECT coalesce(jsonb_agg(jsonb_build_array(details->>'feature',
             details->>'failure_code', jsonb_array_length(details->'usage_record_ids'))), '[]')::text
         FROM audit_logs WHERE action = 'ai.failed_after_call'",
    )
    .await;
    if bad_answers < 2 {
        assert_eq!(failed.as_deref(), Some("[]"));
        assert!(matches!(draft.status, SynthesisStatus::Completed));
        assert_eq!(draft.items.unwrap()[0].evidence.len(), 1);
        assert_eq!(audits, 1);
    } else {
        assert!(matches!(draft.status, SynthesisStatus::Failed));
        assert!(draft.items.is_none());
        assert_eq!(audits, 0);
        assert_eq!(
            failed.as_deref(),
            Some(r#"[["interviews.copilot_scorecard", "synthesis_failed", 2]]"#)
        );
        let next = synthesis::request(&mut tx, access, id, &|| now)
            .await
            .unwrap();
        assert_ne!(next, first);
    }
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn synthesis_repairs_an_answer_with_a_badly_typed_attribute_id() {
    synthesis_with_badly_typed_answer(1).await;
}

#[tokio::test]
async fn synthesis_fails_the_draft_when_the_repair_is_badly_typed_too() {
    synthesis_with_badly_typed_answer(2).await;
}
