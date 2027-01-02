//! The turn loop and the attempt recording (interviews spec §6.5).
use super::*;
use ats_core::{
    ai::{FakeProvider, LlmError, TranscribeStep},
    extensions::interviewer::{
        Answer, AnswerClip, Attempt, AttemptMode, Question, QuestionKind, RecordingUpload,
        StartAttempt, Upload,
    },
    ids::InterviewAttemptId,
    storage::{LocalFsObjectStore, ObjectStore},
};
use std::{sync::Arc, time::Duration};

/// A WebM header and one audio track; the last byte is the track type.
const AUDIO: &[u8] = b"\x1a\x45\xdf\xa3\x87\x42\x82\x84webm\x18\x53\x80\x67\xff\x16\x54\xae\x6b\x85\xae\x83\x83\x81\x02";

struct Room {
    app: common::EnterpriseApp,
    provider: Arc<Interviewer>,
    fake: Arc<FakeProvider>,
    store: Arc<dyn ObjectStore>,
    id: InterviewId,
    token: String,
    _dir: tempfile::TempDir,
}

impl Room {
    async fn new() -> Self {
        let mut app = common::EnterpriseApp::new().await;
        let (id, auth) = consented_room(&mut app).await;
        testing::system_scalar(
            &app.pool,
            &format!(
                "UPDATE jobs SET title='Engineer [[interview-script:interview-room-journey]]'
                 WHERE organization_id='{}' RETURNING title",
                app.organization
            ),
        )
        .await
        .unwrap();
        let fake = Arc::new(FakeProvider::new());
        ats_ee::interviewer::next_step::register_fixtures(&fake);
        let gateway = testing::ai_feature::fake_gateway(
            fake.clone(),
            Arc::new(ats_core::ai::ManualClock::new(common::now()).holding_every_sleep()),
        )
        .with_authorization_pool(app.pool.clone());
        let dir = tempfile::tempdir().unwrap();
        let store: Arc<dyn ObjectStore> = Arc::new(LocalFsObjectStore::new(
            dir.path().to_path_buf(),
            ats_core::secret::Secret::new(vec![7; 32]),
            1024,
            Arc::new(ats_core::ai::SystemClock),
        ));
        let provider = Arc::new(
            service(&app, Some(RoomKey::new([7; 32])))
                .with_planner(gateway, ats_core::testing::digest_keys())
                .with_recordings(store.clone()),
        );
        Self {
            app,
            provider,
            fake,
            store,
            id,
            token: auth.strip_prefix("Interview ").unwrap().to_owned(),
            _dir: dir,
        }
    }

    async fn call(&self, operation: RoomOperation) -> Result<RoomResult, Error> {
        room_request(
            &self.app,
            &self.provider,
            &self.token,
            "127.0.0.1".parse().unwrap(),
            operation,
        )
        .await
    }

    async fn start(&self, mode: AttemptMode) -> Attempt {
        match self.call(RoomOperation::Start(StartAttempt { mode })).await {
            Ok(RoomResult::Attempt(attempt)) => attempt,
            _ => panic!("the attempt does not start"),
        }
    }

    async fn answer(&self, attempt: Uuid, clip: AnswerClip) -> Result<Answer, Error> {
        match self
            .call(RoomOperation::Answer(
                InterviewAttemptId::from_uuid(attempt),
                clip,
            ))
            .await?
        {
            RoomResult::Answer(answer) => Ok(answer),
            _ => panic!("not an answer"),
        }
    }

    async fn record(&self, attempt: Uuid) -> Result<(), Error> {
        let upload = RecordingUpload {
            content_type: "audio/webm".to_owned(),
            limit: 1024,
            body: Box::pin(futures_util::stream::iter([Ok(AUDIO.to_vec())])),
        };
        match self
            .call(RoomOperation::Recording(
                InterviewAttemptId::from_uuid(attempt),
                upload,
            ))
            .await?
        {
            RoomResult::Recorded => Ok(()),
            _ => panic!("not recorded"),
        }
    }

    async fn scalar(&self, sql: &str) -> String {
        testing::system_scalar(
            &self.app.pool,
            &sql.replace("$org", &format!("'{}'", self.app.organization))
                .replace("$id", &format!("'{}'", self.id)),
        )
        .await
        .unwrap()
    }
}

/// The `n`-th clip of an attempt, answering `question`.
fn clip(question: &Question, n: u32) -> AnswerClip {
    AnswerClip {
        received_at: common::now(),
        client_turn_id: Uuid::new_v4(),
        question_id: question.question_id,
        start_ms: n * 1_000,
        end_ms: n * 1_000 + 900,
        audio: Upload {
            content_type: "audio/webm;codecs=opus".to_owned(),
            bytes: AUDIO.to_vec(),
        },
    }
}

fn again(clip: &AnswerClip) -> AnswerClip {
    AnswerClip {
        received_at: clip.received_at,
        client_turn_id: clip.client_turn_id,
        question_id: clip.question_id,
        start_ms: clip.start_ms,
        end_ms: clip.end_ms,
        audio: Upload {
            content_type: clip.audio.content_type.clone(),
            bytes: clip.audio.bytes.clone(),
        },
    }
}

/// Answers every question and follow-up until the attempt ends.
async fn answer_all(room: &Room, attempt: &Attempt) -> usize {
    let mut question = attempt
        .question
        .as_ref()
        .map(|q| (q.question_id, q.text.clone()));
    let mut answers = 0;
    while let Some((question_id, text)) = question {
        answers += 1;
        let next = Question {
            question_id,
            kind: QuestionKind::Question,
            text,
        };
        let answer = room
            .answer(attempt.id, clip(&next, answers as u32))
            .await
            .unwrap();
        question = answer.next.map(|q| (q.question_id, q.text));
    }
    answers
}

#[tokio::test]
async fn an_official_attempt_runs_to_completion_and_keeps_its_recording() {
    let room = Room::new().await;
    let attempt = room.start(AttemptMode::Official).await;
    let first = attempt.question.as_ref().unwrap();

    let sent = clip(first, 1);
    let answer = room.answer(attempt.id, again(&sent)).await.unwrap();
    assert!(answer.heard.starts_with("At Northwind"));
    let follow_up = answer.next.unwrap();
    assert!(matches!(follow_up.kind, QuestionKind::FollowUp));
    assert_eq!(follow_up.question_id, first.question_id);

    // The same client turn returns the stored result and is transcribed once.
    let repeated = room.answer(attempt.id, sent).await.unwrap();
    assert_eq!(repeated.heard, answer.heard);
    assert_eq!(repeated.next.unwrap().text, follow_up.text);
    assert_eq!(room.fake.transcribe_requests().len(), 1);

    let second = room
        .answer(attempt.id, clip(&follow_up, 2))
        .await
        .unwrap()
        .next
        .unwrap();
    assert!(matches!(second.kind, QuestionKind::Question));
    assert_ne!(second.question_id, first.question_id);

    let mut question = Some(second);
    let mut n = 2;
    while let Some(next) = question {
        n += 1;
        question = room.answer(attempt.id, clip(&next, n)).await.unwrap().next;
    }
    assert_eq!(n, 10, "five questions, each with one follow-up");
    assert_eq!(
        room.scalar("SELECT status || ':' || jsonb_array_length(transcript_segments_json) FROM interviews WHERE organization_id=$org AND id=$id").await,
        "completed:20"
    );

    room.record(attempt.id).await.unwrap();
    room.record(attempt.id).await.unwrap();
    let key = room
        .scalar("SELECT recording_object_key FROM interviews WHERE organization_id=$org AND id=$id")
        .await;
    assert_eq!(
        room.scalar("SELECT recording_object_key FROM interview_attempts WHERE organization_id=$org AND interview_id=$id AND mode='official'").await,
        key
    );
    let key = ats_core::storage::ObjectKey::parse_stored(&key).unwrap();
    assert_eq!(room.store.get(&key).await.unwrap().bytes, AUDIO);
    assert_eq!(
        room.scalar(
            "SELECT count(*)::text FROM interview_pending_uploads WHERE organization_id=$org"
        )
        .await,
        "0"
    );

    // Transcript text never enters an AI audit payload.
    assert_eq!(
        room.scalar("SELECT count(*)::text FROM ai_scoring_audit_logs WHERE organization_id=$org AND to_jsonb(ai_scoring_audit_logs)::text LIKE '%Northwind%'").await,
        "0"
    );
}

#[tokio::test]
async fn practice_asks_one_question_shows_what_was_heard_and_keeps_no_turn() {
    let room = Room::new().await;
    let attempt = room.start(AttemptMode::Practice).await;
    assert_eq!(answer_all(&room, &attempt).await, 1);
    assert_eq!(
        room.scalar("SELECT count(*)::text FROM interview_turns WHERE organization_id=$org")
            .await,
        "0"
    );
    assert!(room.fake.requests().is_empty(), "no next-step call");
    assert_eq!(
        room.scalar("SELECT count(*)::text FROM ai_scoring_audit_logs WHERE organization_id=$org AND to_jsonb(ai_scoring_audit_logs)::text LIKE '%Northwind%'").await,
        "0",
        "a practice answer never enters an AI audit payload"
    );
}

#[tokio::test]
async fn invalid_clips_are_refused_before_any_provider_call() {
    let room = Room::new().await;
    let attempt = room.start(AttemptMode::Practice).await;
    let question = attempt.question.as_ref().unwrap();

    let mut video = clip(question, 1);
    *video.audio.bytes.last_mut().unwrap() = 1;
    assert!(matches!(
        room.answer(attempt.id, video).await,
        Err(Error::InvalidMedia("media.video_not_allowed"))
    ));
    let mut text = clip(question, 1);
    text.audio.content_type = "text/plain".to_owned();
    assert!(matches!(
        room.answer(attempt.id, text).await,
        Err(Error::UnsupportedMedia)
    ));
    for (start_ms, end_ms) in [(900, 900), (900, 100), (0, 120_001)] {
        let mut wrong = clip(question, 1);
        (wrong.start_ms, wrong.end_ms) = (start_ms, end_ms);
        assert!(matches!(
            room.answer(attempt.id, wrong).await,
            Err(Error::InvalidMedia("media.invalid_offsets"))
        ));
    }
    assert!(room.fake.transcribe_requests().is_empty());
}

#[tokio::test]
async fn a_failed_turn_may_be_claimed_three_times() {
    let room = Room::new().await;
    let attempt = room.start(AttemptMode::Official).await;
    let sent = clip(attempt.question.as_ref().unwrap(), 1);
    for _ in 0..3 {
        room.fake
            .script_transcription(TranscribeStep::Fail(LlmError::ProviderRejected {
                status: 500,
            }));
    }
    for _ in 0..3 {
        assert!(matches!(
            room.answer(attempt.id, again(&sent)).await,
            Err(Error::RetryableUnavailable(_))
        ));
    }
    let calls = room.fake.transcribe_requests().len();
    assert!(matches!(
        room.answer(attempt.id, sent).await,
        Err(Error::StateConflict)
    ));
    assert_eq!(room.fake.transcribe_requests().len(), calls);
}

#[tokio::test]
async fn a_live_claim_is_not_transcribed_twice_and_commits_nothing_after_the_attempt_ends() {
    let room = Room::new().await;
    let attempt = room.start(AttemptMode::Official).await;
    let sent = clip(attempt.question.as_ref().unwrap(), 1);
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    room.fake.script_transcription(TranscribeStep::Gated {
        started: started.clone(),
        release: release.clone(),
    });

    let first = room.answer(attempt.id, again(&sent));
    let meanwhile = async {
        started.notified().await;
        assert!(matches!(
            room.answer(attempt.id, sent).await,
            Err(Error::TurnClaimed(left)) if left <= Duration::from_secs(60)
        ));
        // The deadline job ends the attempt while the provider still works.
        let job = ats_ee::interviewer::AttemptDeadline {
            organization_id: room.app.organization.as_uuid(),
            business_unit_id: room.app.unit.as_uuid(),
            interview_id: room.id.as_uuid(),
            attempt_id: attempt.id,
        };
        move_deadline(&room.app, &job, 31).await;
        assert!(
            ats_ee::interviewer::attempt_deadline(&room.app.pool, job)
                .await
                .unwrap()
        );
        release.notify_one();
    };
    let (first, ()) = tokio::join!(first, meanwhile);
    assert!(matches!(first, Err(Error::StateConflict)));
    assert_eq!(
        room.scalar("SELECT count(*)::text FROM interview_turns WHERE organization_id=$org AND kind='answer' AND text<>''").await,
        "0"
    );
}

const REVOCATIONS: [&str; 5] = ["resend", "cancel", "opt_out", "expiry", "correction"];

impl Room {
    async fn link(&self) -> RoomLink {
        authenticate(&self.app.pool, &RoomKey::new([7; 32]), &self.token)
            .await
            .unwrap()
    }

    async fn end(&self, attempt: Uuid) {
        let id = InterviewAttemptId::from_uuid(attempt);
        assert!(matches!(
            self.call(RoomOperation::End(id)).await,
            Ok(RoomResult::Attempt(_))
        ));
    }

    async fn upload(&self, attempt: Uuid, upload: RecordingUpload) -> Result<(), Error> {
        let id = InterviewAttemptId::from_uuid(attempt);
        match self.call(RoomOperation::Recording(id, upload)).await? {
            RoomResult::Recorded => Ok(()),
            _ => panic!("not recorded"),
        }
    }

    /// Moves the end of every attempt `minutes` into the past.
    async fn ended_ago(&self, minutes: u32) {
        let mut tx = testing::tenant_tx(&self.app.pool, self.app.organization).await;
        testing::execute_plain(
            &mut tx,
            &format!(
                "UPDATE interview_attempts SET
                   started_at=clock_timestamp()-interval '{minutes} minutes 2 seconds',
                   deadline_at=clock_timestamp()-interval '{minutes} minutes 1 second',
                   ended_at=clock_timestamp()-interval '{minutes} minutes'
                 WHERE organization_id='{}'",
                self.app.organization
            ),
        )
        .await;
        tx.commit().await.unwrap();
    }
}

fn recording(last_byte: u8) -> RecordingUpload {
    let mut bytes = AUDIO.to_vec();
    *bytes.last_mut().unwrap() = last_byte;
    RecordingUpload {
        content_type: "audio/webm".to_owned(),
        limit: 1024,
        body: Box::pin(futures_util::stream::iter([Ok(bytes)])),
    }
}

#[tokio::test]
async fn a_revocation_between_the_claim_and_the_commit_of_a_turn_writes_nothing() {
    for action in REVOCATIONS {
        let room = Room::new().await;
        let attempt = room.start(AttemptMode::Official).await;
        let link = room.link().await;
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        room.fake.script_transcription(TranscribeStep::Gated {
            started: started.clone(),
            release: release.clone(),
        });
        let sent = clip(attempt.question.as_ref().unwrap(), 1);
        let turn = room.answer(attempt.id, sent);
        let change = async {
            started.notified().await;
            revoke(&room.app, &link, room.id, action).await;
            release.notify_one();
        };
        let (turn, ()) = tokio::join!(turn, change);
        // Expiry starts nothing new; an attempt in progress runs to its own deadline (§6.4).
        let expiry = action == "expiry";
        assert_eq!(turn.is_ok(), expiry, "{action}");
        assert_eq!(
            room.scalar("SELECT count(*)::text FROM interview_turns WHERE organization_id=$org AND kind='answer' AND text<>''").await,
            if expiry { "1" } else { "0" },
            "{action}"
        );
    }
}

#[tokio::test]
async fn a_revocation_during_a_recording_upload_attaches_nothing_and_queues_the_object() {
    for action in REVOCATIONS {
        let room = Room::new().await;
        let attempt = room.start(AttemptMode::Official).await;
        room.end(attempt.id).await;
        let link = room.link().await;
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let (sending, go) = (started.clone(), release.clone());
        let upload = RecordingUpload {
            content_type: "audio/webm".to_owned(),
            limit: 1024,
            body: Box::pin(futures_util::stream::once(async move {
                sending.notify_one();
                go.notified().await;
                Ok(AUDIO.to_vec())
            })),
        };
        let change = async {
            started.notified().await;
            revoke(&room.app, &link, room.id, action).await;
            if action == "expiry" {
                // With no attempt in progress, the sweep expires the interview.
                let org = room.app.organization;
                assert!(
                    ats_ee::interviewer::expire(&room.app.pool, org, room.app.unit, room.id)
                        .await
                        .unwrap()
                );
            }
            release.notify_one();
        };
        let (uploaded, ()) = tokio::join!(room.upload(attempt.id, upload), change);
        assert!(uploaded.is_err(), "{action}");
        assert_eq!(
            room.scalar("SELECT count(*)::text FROM interview_attempts WHERE organization_id=$org AND num_nonnulls(recording_object_key, recording_sha256) > 0").await,
            "0",
            "{action}"
        );
        assert_eq!(
            room.scalar("SELECT (count(*) > 0)::text FROM object_deletions WHERE organization_id=$org AND object_key LIKE '%/recordings/%'").await,
            "true",
            "{action}"
        );
    }
}

#[tokio::test]
async fn a_recording_is_taken_for_fifteen_minutes_and_only_without_video() {
    let room = Room::new().await;
    let attempt = room.start(AttemptMode::Official).await;
    room.end(attempt.id).await;
    assert!(matches!(
        room.upload(attempt.id, recording(1)).await,
        Err(Error::InvalidMedia("media.video_not_allowed"))
    ));
    room.ended_ago(16).await;
    assert!(matches!(
        room.upload(attempt.id, recording(2)).await,
        Err(Error::StateConflict)
    ));
    room.ended_ago(14).await;
    room.upload(attempt.id, recording(2)).await.unwrap();
}

#[tokio::test]
async fn the_attempt_not_chosen_loses_its_recording_and_takes_no_other() {
    let room = Room::new().await;
    let first = room.start(AttemptMode::Official).await;
    room.end(first.id).await;
    room.upload(first.id, recording(2)).await.unwrap();

    let second = room.start(AttemptMode::Official).await;
    answer_all(&room, &second).await;
    assert_eq!(
        room.scalar("SELECT num_nulls(recording_object_key, recording_size_bytes, recording_sha256)::text FROM interview_attempts WHERE organization_id=$org AND number=1 AND mode='official'").await,
        "3"
    );
    assert_eq!(
        room.scalar("SELECT count(*)::text FROM object_deletions WHERE organization_id=$org AND object_key LIKE '%/recordings/%' AND reason<>'upload_reconcile'").await,
        "1"
    );
    assert!(matches!(
        room.upload(first.id, recording(2)).await,
        Err(Error::StateConflict)
    ));
}

/// A final state without a transcript keeps nothing of an attempt, also of one that had ended
/// before it (§6.1). The sweep takes an upload that arrived after `expires_at` with it.
#[tokio::test]
async fn cancel_and_expiry_delete_the_content_of_attempts_that_had_ended() {
    for action in ["cancel", "expiry"] {
        let room = Room::new().await;
        let attempt = room.start(AttemptMode::Official).await;
        room.answer(attempt.id, clip(attempt.question.as_ref().unwrap(), 1))
            .await
            .unwrap();
        room.end(attempt.id).await;
        let link = room.link().await;
        if action == "cancel" {
            // A cancel closes the link, so the upload comes first.
            room.upload(attempt.id, recording(2)).await.unwrap();
            revoke(&room.app, &link, room.id, action).await;
        } else {
            revoke(&room.app, &link, room.id, action).await;
            room.upload(attempt.id, recording(2)).await.unwrap();
            let org = room.app.organization;
            assert!(
                ats_ee::interviewer::expire(&room.app.pool, org, room.app.unit, room.id)
                    .await
                    .unwrap()
            );
        }
        assert_no_attempt_content(&room, action).await;
    }
}

async fn assert_no_attempt_content(room: &Room, action: &str) {
    assert_eq!(
        room.scalar("SELECT count(*)::text FROM interview_turns WHERE organization_id=$org")
            .await,
        "0",
        "{action}"
    );
    assert_eq!(
        room.scalar("SELECT count(*)::text FROM interview_attempts WHERE organization_id=$org AND num_nonnulls(plan, recording_object_key, recording_size_bytes, recording_sha256) > 0").await,
        "0",
        "{action}"
    );
    assert_eq!(
        room.scalar("SELECT status FROM interview_attempts WHERE organization_id=$org")
            .await,
        "ended_by_candidate",
        "{action}"
    );
    assert_eq!(
        room.scalar("SELECT count(*)::text FROM object_deletions WHERE organization_id=$org AND object_key LIKE '%/recordings/%' AND reason<>'upload_reconcile'").await,
        "1",
        "{action}"
    );
}
