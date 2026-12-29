//! Recorded interviews, using the production consent guard and transcript index.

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
    Access,
    Upload,
    Timestamp,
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
    (database, pool, org, access, upload, now)
}

#[tokio::test]
async fn consent_and_role_changes_guard_the_transcript_and_its_search_index() {
    let (_database, pool, org, access, upload, now) = fixture().await;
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
        assert_eq!(
            testing::count_rows(&mut tx, "interview_transcript_segments").await,
            2
        );
        tx.commit().await.unwrap();
    }
}

#[test]
fn postgres_search_matches_the_linear_reference() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (_database, pool, org, access, upload, now) = runtime.block_on(fixture());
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
