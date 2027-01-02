//! Exercise both credentialed projections against the same dormant submission.

use std::time::Duration;

use ats_core::assessments::credential::AssessmentLinkKey;
use ats_core::assessments::deadline::Status;
use ats_core::assessments::runner::{self, RunnerError};
use ats_core::db;
use ats_core::ids::UserId;
use ats_core::testing::{self, TestDatabase, pipeline::insert_application};
use serde_json::json;
use uuid::Uuid;

#[tokio::test]
async fn reads_bind_one_issuance_and_never_project_the_scoring_snapshot() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "runner-read").await;
    let actor = UserId::new();
    let at = "2026-01-01T00:00:00Z".parse().unwrap();
    let email = "reader@example.test";
    let candidate =
        testing::insert_candidate(&pool, org, unit, actor, "Candidate", email, at).await;
    let app = insert_application(&pool, org, unit, candidate, actor, at).await;
    let final_app = insert_application(&pool, org, unit, candidate, actor, at).await;
    let other = insert_application(&pool, org, unit, candidate, actor, at).await;
    let pending = Uuid::new_v4();
    let final_id = Uuid::new_v4();
    let template = Uuid::new_v4();
    let submission = Uuid::new_v4();
    let question = Uuid::new_v4();
    let option = Uuid::new_v4();
    let yes = Uuid::new_v4();
    let questions = json!([{"id":question,"type":"single_choice","prompt":"Choose one",
        "options":[{"id":option,"label":"First","correct":true},{"id":Uuid::new_v4(),"label":"Second"}],
        "points":10},
        {"id":Uuid::new_v4(),"type":"single_choice","prompt":"Confirm",
         "options":[{"id":yes,"label":"Yes","correct":false},
                    {"id":Uuid::new_v4(),"label":"No","correct":false}],
         "points":0,"knockout":{"disqualifying_option_ids":[yes]}}]);
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO assessment_templates
        (id, organization_id, business_unit_id, kind, title, language, instructions, questions, created_by, created_at, updated_at)
        VALUES ($1,$2,$3,'questionnaire','Sample','en-US','',$4,$5,now(),now())")
        .bind(template).bind(org.as_uuid()).bind(unit.as_uuid()).bind(questions)
        .bind(json!({"kind":"user","id":actor})).execute(&mut *tx).await.unwrap();
    for (id, app) in [(submission, app), (final_id, final_app), (pending, other)] {
        sqlx::query(
            "INSERT INTO assessment_submissions
        (id,organization_id,business_unit_id,job_id,application_id,candidate_id,template_id,kind,
        template_snapshot,invited_stage_id,invited_transition_id,expires_at,recipient_email_sha256,
        invitation_email,invited_by,created_at,updated_at)
        SELECT $1,t.organization_id,t.business_unit_id,$2,$3,$4,t.id,t.kind,to_jsonb(t),$5,$6,
        now()+interval '7 days',$7,'sent',t.created_by,now(),now()
        FROM assessment_templates t WHERE t.organization_id=$8 AND t.id=$9",
        )
        .bind(id)
        .bind(app.job_id)
        .bind(app.application_id)
        .bind(candidate.as_uuid())
        .bind(app.applied_stage_id)
        .bind(app.transition_id)
        .bind(runner::recipient_digest(email))
        .bind(org.as_uuid())
        .bind(template)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();

    let key = AssessmentLinkKey::parse(testing::TEST_OFFER_LINK_KEY).unwrap();
    let token = key.issue(submission, 1);
    let ip = "203.0.113.1".parse().unwrap();
    let timeout = Duration::from_secs(2);
    let current = |token| runner::current(&pool, &key, token, ip, timeout, "https://example.test");
    let status = |token| runner::submit_status(&pool, &key, token, ip, timeout);
    let invitation = serde_json::to_value(current(&token).await.unwrap()).unwrap();
    assert!(invitation.get("items").is_none() && invitation.get("answers").is_none());
    assert!(status(&token).await.unwrap().status == Status::Invited);
    let token = key.issue(final_id, 1);
    let queue = ats_core::assessments::jobs::Producer::build(pool.clone())
        .await
        .unwrap();
    let stage_entry = testing::pipeline::stage_entry_queue(&pool).await;
    let runner = runner::Runner {
        stage_entry: &stage_entry,
        pool: &pool,
        key: &key,
        token: &token,
        ip,
        lock_timeout: timeout,
        origin: "https://example.test",
    };
    let notice = current(&token).await.unwrap().notice;
    assert!(matches!(
        runner.start(&queue, notice.version, "stale").await,
        Err(RunnerError::NoticeChanged(_))
    ));
    // Reject the actual queue insert and verify the entire start rolled back.
    sqlx::query("ALTER TABLE underway.task ADD CONSTRAINT reject_finalization CHECK (task_queue_name <> 'assessments.finalize')")
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        runner.start(&queue, notice.version, &notice.sha256).await,
        Err(RunnerError::Database(_))
    ));
    assert!(status(&token).await.unwrap().status == Status::Invited);
    sqlx::query("ALTER TABLE underway.task DROP CONSTRAINT reject_finalization")
        .execute(&pool)
        .await
        .unwrap();
    let first = runner
        .start(&queue, notice.version, &notice.sha256)
        .await
        .unwrap();
    let resumed = runner
        .start(&queue, notice.version, &notice.sha256)
        .await
        .unwrap();
    assert_eq!(first.started_at, resumed.started_at);
    assert_eq!(first.deadline_at.as_ref(), Some(&first.expires_at));
    assert_eq!(first.deadline_at, resumed.deadline_at);
    let jobs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM underway.task WHERE task_queue_name='assessments.finalize'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(jobs, 1);
    let cutoff =
        first.expires_at.parse::<jiff::Timestamp>().unwrap() + jiff::SignedDuration::from_secs(30);
    let job = ats_core::queue::AssessmentFinalization {
        organization_id: org.as_uuid(),
        submission_id: final_id,
    };
    let scheduled = async |job: ats_core::queue::AssessmentFinalization| {
        sqlx::query_scalar::<_, i64>(
            "SELECT (extract(epoch FROM created_at + delay)*1000000)::bigint
             FROM underway.task WHERE task_queue_name='assessments.finalize'
         AND input->'step_input' = $1::jsonb ORDER BY created_at + delay",
        )
        .bind(sqlx::types::Json(job))
        .fetch_all(&pool)
        .await
        .unwrap()
    };
    assert_eq!(scheduled(job).await, [cutoff.as_microsecond()]);
    runner::at_test_time(
        cutoff,
        queue.run_finalization(&pool, job, timeout, Some(&stage_entry)),
    )
    .await
    .unwrap();
    assert_eq!(
        scheduled(job).await,
        [cutoff.as_microsecond(), cutoff.as_microsecond() + 1_000_000]
    );
    assert!(status(&token).await.unwrap().status == Status::Started);
    let answer = serde_json::from_value(json!({"revision":2,"option_id":option})).unwrap();
    let saved = runner.save(&question.to_string(), answer).await.unwrap();
    assert_eq!(saved.revision, 2);
    let older = serde_json::from_value(json!({"revision":1,"option_id":option})).unwrap();
    assert_eq!(
        runner
            .save(&question.to_string(), older)
            .await
            .unwrap()
            .revision,
        2
    );
    let mut tx = testing::tenant_tx(&pool, org).await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE assessment_submissions SET invitation_email='sending', attempts=1,
         claimed_until=now()+interval '1 minute', claim_token=gen_random_uuid(),
         frozen_delivery=jsonb_build_object('recipient','{email}')
         WHERE organization_id='{org}' AND business_unit_id='{unit}' AND id='{final_id}'"
        ),
    )
    .await;
    tx.commit().await.unwrap();
    let final_state = runner::at_test_time(cutoff, runner.submit(None))
        .await
        .unwrap();
    let rows = testing::snapshot(&pool, "assessment_submissions").await;
    let row = rows
        .iter()
        .find(|row| row.contains(&final_id.to_string()))
        .unwrap();
    let row: serde_json::Value = serde_json::from_str(row).unwrap();
    assert_eq!(row["invitation_email"], "failed");
    for field in ["claimed_until", "claim_token", "frozen_delivery"] {
        assert!(row[field].is_null());
    }
    assert!(final_state.status == Status::Submitted);
    assert!(final_state.answers.is_none() && final_state.items.is_none());
    assert!(matches!(
        runner.submit(None).await,
        Err(RunnerError::Finalized)
    ));
    let token = key.issue(submission, 1);
    let update = |id: Uuid, sql: &'static str| {
        let pool = &pool;
        async move {
            let mut tx = pool.begin().await.unwrap();
            sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
                .bind(org.to_string())
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query(sql)
                .bind(org.as_uuid())
                .bind(id)
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
    };
    // A worker need not mark the invitation expired for the database clock to reject it.
    update(
        submission,
        "UPDATE assessment_submissions SET expires_at=clock_timestamp()
        WHERE organization_id=$1 AND id=$2",
    )
    .await;
    assert!(matches!(current(&token).await, Err(RunnerError::Invalid)));
    assert!(matches!(status(&token).await, Err(RunnerError::Invalid)));
    update(
        submission,
        "UPDATE assessment_submissions SET expires_at=clock_timestamp()+interval '7 days'
        WHERE organization_id=$1 AND id=$2",
    )
    .await;
    update(submission, "UPDATE assessment_submissions SET status='started', started_at=now(), deadline_at=expires_at,
        notice_version=1, notice_sha256=repeat('a',64) WHERE organization_id=$1 AND id=$2").await;
    let mut started = current(&token).await.unwrap();
    let mut clock = status(&token).await.unwrap();
    // Each read samples the database clock. Hold only that field fixed for byte comparisons.
    started.server_now = at.to_string();
    clock.server_now = at.to_string();
    let started_bytes = serde_json::to_vec(&started).unwrap();
    let clock_bytes = serde_json::to_vec(&clock).unwrap();
    let started = serde_json::to_value(started).unwrap();
    assert_eq!(started["answers"], json!({}));
    assert_eq!(
        started["items"][0]["options"][0],
        json!({"id":option,"label":"First"})
    );
    let clock = serde_json::to_value(clock).unwrap();
    assert_eq!(clock.as_object().unwrap().len(), 3);
    assert_eq!(clock["deadline_at"], started["deadline_at"]);
    update(
        submission,
        "UPDATE assessment_submissions SET
        template_snapshot=jsonb_set(jsonb_set(jsonb_set(jsonb_set(template_snapshot,
        '{questions,0,options,0,correct}', 'false'), '{questions,0,options,1,correct}', 'true'),
        '{questions,0,points}', '5'), '{questions,1,knockout,disqualifying_option_ids,0}',
        template_snapshot #> '{questions,1,options,1,id}'),
        passing_score=80, advance_to_stage_id=invited_stage_id
        WHERE organization_id=$1 AND id=$2",
    )
    .await;
    let mut changed = current(&token).await.unwrap();
    let mut changed_clock = status(&token).await.unwrap();
    changed.server_now = at.to_string();
    changed_clock.server_now = at.to_string();
    assert_eq!(serde_json::to_vec(&changed).unwrap(), started_bytes);
    assert_eq!(serde_json::to_vec(&changed_clock).unwrap(), clock_bytes);
    let job = ats_core::queue::AssessmentFinalization {
        organization_id: org.as_uuid(),
        submission_id: submission,
    };
    let early = runner::finalize_due(&pool, job, timeout, Some(&stage_entry))
        .await
        .unwrap();
    let cutoff = started["deadline_at"]
        .as_str()
        .unwrap()
        .parse::<jiff::Timestamp>()
        .unwrap()
        + jiff::SignedDuration::from_secs(30);
    let second = jiff::SignedDuration::from_secs(1);
    assert!(matches!(
        early,
        runner::Due::Defer { cutoff: stored, retry_at } if stored == cutoff && retry_at == cutoff + second
    ));
    update(
        submission,
        "UPDATE assessment_submissions SET deadline_at=clock_timestamp()-interval '31 seconds'
        WHERE organization_id=$1 AND id=$2",
    )
    .await;
    let (_, count, oldest) = ats_core::assessments::jobs::overdue(&pool).await.unwrap();
    assert_eq!((count, oldest), (0, 0));
    update(
        submission,
        "UPDATE assessment_submissions SET deadline_at=clock_timestamp()-interval '20 minutes 30 seconds'
        WHERE organization_id=$1 AND id=$2",
    ).await;
    let (observed, count, oldest) = ats_core::assessments::jobs::overdue(&pool).await.unwrap();
    assert_eq!(count, 1);
    assert!(oldest >= 20 * 60);
    let (foreign, _) = testing::create_organization(&pool, "runner-foreign").await;
    let wrong_tenant = ats_core::queue::AssessmentFinalization {
        organization_id: foreign.as_uuid(),
        submission_id: submission,
    };
    let before = testing::snapshot(&pool, "assessment_submissions").await;
    let mut held = testing::tenant_tx(&pool, org).await;
    testing::execute_plain(&mut held, &format!(
        "SELECT id FROM assessment_submissions WHERE organization_id='{org}' AND id='{submission}' FOR UPDATE"
    )).await;
    assert!(matches!(
        runner::finalize_due(
            &pool,
            wrong_tenant,
            Duration::from_millis(50),
            Some(&stage_entry)
        )
        .await
        .unwrap(),
        runner::Due::Done
    ));
    held.rollback().await.unwrap();
    assert_eq!(
        testing::snapshot(&pool, "assessment_submissions").await,
        before
    );
    assert!(status(&token).await.unwrap().status == Status::Started);
    let mut admitted = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended('assessments.cutoff:' || $1::text, 0))")
        .bind(submission).execute(&mut *admitted).await.unwrap();
    let cutoff = status(&token)
        .await
        .unwrap()
        .deadline_at
        .unwrap()
        .parse::<jiff::Timestamp>()
        .unwrap()
        + jiff::SignedDuration::from_secs(30);
    let deferred = runner::at_test_time(
        observed,
        runner::finalize_due(&pool, job, timeout, Some(&stage_entry)),
    )
    .await
    .unwrap();
    let runner::Due::Defer {
        cutoff: stored,
        retry_at,
    } = deferred
    else {
        panic!("an admitted save must defer finalization")
    };
    assert_eq!(stored, cutoff);
    assert_eq!(retry_at, observed + second);
    let retry = async |at: jiff::Timestamp, timeout| {
        let before = scheduled(job).await;
        runner::at_test_time(
            at,
            queue.run_finalization(&pool, job, timeout, Some(&stage_entry)),
        )
        .await
        .unwrap();
        let after = scheduled(job).await;
        let due = at.as_microsecond() + 1_000_000;
        assert_eq!(after.len(), before.len() + 1);
        assert_eq!(after.iter().filter(|&&time| time == due).count(), 1);
        assert!(!before.contains(&due));
        assert!(due > at.as_microsecond());
        jiff::Timestamp::from_microsecond(due).unwrap()
    };
    let retry_at = retry(retry_at, timeout).await;
    ats_core::assessments::jobs::sweep(&pool, org, timeout, Some(&stage_entry))
        .await
        .unwrap();
    assert!(status(&token).await.unwrap().status == Status::Started);
    let (later, count, age) = ats_core::assessments::jobs::overdue(&pool).await.unwrap();
    assert!(later > observed && count == 1 && age >= oldest);
    admitted.rollback().await.unwrap();

    let mut locked = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.to_string())
        .execute(&mut *locked)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM candidates WHERE organization_id=$1 AND business_unit_id=$2 AND id=$3 FOR UPDATE")
        .bind(org.as_uuid()).bind(unit.as_uuid()).bind(candidate.as_uuid())
        .fetch_one(&mut *locked).await.unwrap();
    let deferred = runner::at_test_time(
        retry_at,
        runner::finalize_due(&pool, job, Duration::from_millis(50), Some(&stage_entry)),
    )
    .await
    .unwrap();
    assert!(matches!(
        deferred,
        runner::Due::Defer { cutoff: stored, retry_at: next } if stored == cutoff && next == retry_at + second
    ));
    let retry_at = retry(retry_at, Duration::from_millis(50)).await;
    locked.rollback().await.unwrap();
    let candidate_runner = runner::Runner {
        stage_entry: &stage_entry,
        pool: &pool,
        key: &key,
        token: &token,
        ip,
        lock_timeout: timeout,
        origin: "https://example.test",
    };
    let late = serde_json::from_value(json!({"revision":5,"option_id":option})).unwrap();
    assert!(matches!(
        candidate_runner.save(&question.to_string(), late).await,
        Err(RunnerError::TimeOver)
    ));
    runner::at_test_time(
        retry_at,
        queue.run_finalization(&pool, job, timeout, Some(&stage_entry)),
    )
    .await
    .unwrap();
    assert!(matches!(
        runner::finalize_due(&pool, job, timeout, Some(&stage_entry))
            .await
            .unwrap(),
        runner::Due::Done
    ));
    assert!(status(&token).await.unwrap().status == Status::TimedOut);
    assert_eq!(
        testing::snapshot(&pool, "audit_logs")
            .await
            .iter()
            .filter(
                |row| row.contains("assessment.finalized") && row.contains(&submission.to_string())
            )
            .count(),
        1
    );
    let mut tx = testing::tenant_tx(&pool, org).await;
    let result = ats_core::assessments::staff::detail(
        &mut tx,
        unit,
        ats_core::ids::AssessmentSubmissionId::from_uuid(submission),
    )
    .await
    .unwrap();
    assert_eq!(result.earned_points, Some(0));
    assert_eq!(result.total_points, Some(5));
    assert!(result.answers.0.get(&question.to_string()).is_none());
    tx.commit().await.unwrap();
    update(
        submission,
        "UPDATE assessment_submissions SET link_version=2 WHERE organization_id=$1 AND id=$2",
    )
    .await;
    assert!(matches!(current(&token).await, Err(RunnerError::Invalid)));
    assert!(matches!(status(&token).await, Err(RunnerError::Invalid)));
    let replacement = key.issue(submission, 2);
    assert!(current(&replacement).await.is_ok());
    update(
        submission,
        "UPDATE assessment_submissions SET recipient_email_sha256=repeat('0',64)
        WHERE organization_id=$1 AND id=$2",
    )
    .await;
    assert!(matches!(
        current(&replacement).await,
        Err(RunnerError::Invalid)
    ));
    assert!(matches!(
        status(&replacement).await,
        Err(RunnerError::Invalid)
    ));

    let provider = ats_core::privacy::registry::PROVIDERS
        .iter()
        .find(|provider| provider.tables().contains(&"assessment_submissions"))
        .unwrap();
    let reference = ats_core::privacy::registry::CandidateRef {
        business_unit_id: unit,
        candidate_id: candidate,
        at,
    };
    let keys = ats_core::privacy::registry::CurrentKeys::default();
    let mut tx = testing::tenant_tx(&pool, foreign).await;
    provider.erase(&mut tx, &reference, &keys).await.unwrap();
    tx.commit().await.unwrap();
    update(submission, "UPDATE assessment_submissions SET recipient_email_sha256=NULL, invitation_email='shared',
        shared_at=now(), answers=jsonb_build_object(template_snapshot #>> '{questions,0,id}',
            jsonb_build_object('revision',1,'option_id',template_snapshot #>> '{questions,0,options,0,id}')),
        answers_saved_at=now() WHERE organization_id=$1 AND id=$2").await;
    assert!(current(&replacement).await.is_ok());
    let final_token = key.issue(final_id, 1);
    for response in [
        serde_json::to_value(current(&final_token).await.unwrap()).unwrap(),
        serde_json::to_value(status(&final_token).await.unwrap()).unwrap(),
    ] {
        assert_eq!(response["status"], "submitted");
        assert!(response.get("items").is_none() && response.get("answers").is_none());
    }
    let final_bytes = |mut state: runner::RunnerState, mut clock: runner::SubmitStatus| {
        state.server_now = at.to_string();
        clock.server_now = at.to_string();
        serde_json::to_vec(&(state, clock)).unwrap()
    };
    let before = final_bytes(
        current(&final_token).await.unwrap(),
        status(&final_token).await.unwrap(),
    );
    update(
        final_id,
        "UPDATE assessment_submissions SET earned_points=0, knockout_flagged=true
        WHERE organization_id=$1 AND id=$2",
    )
    .await;
    assert_eq!(
        before,
        final_bytes(
            current(&final_token).await.unwrap(),
            status(&final_token).await.unwrap()
        )
    );
    for _ in 0..12 {
        let _ = current(&final_token).await;
    }
    assert!(matches!(
        current(&final_token).await,
        Err(RunnerError::Limited(_))
    ));
    assert!(status(&final_token).await.unwrap().status == Status::Submitted);
    let pending_token = key.issue(pending, 1);
    let pending_runner = runner::Runner {
        stage_entry: &stage_entry,
        token: &pending_token,
        ..runner
    };
    let notice = current(&pending_token).await.unwrap().notice;
    pending_runner
        .start(&queue, notice.version, &notice.sha256)
        .await
        .unwrap();
    pending_runner
        .save(
            &question.to_string(),
            serde_json::from_value(json!({"revision":1,"option_id":option})).unwrap(),
        )
        .await
        .unwrap();
    update(
        pending,
        "UPDATE assessment_submissions SET deadline_at=clock_timestamp()-interval '1 minute'
        WHERE organization_id=$1 AND id=$2",
    )
    .await;
    let mut tx = testing::tenant_tx(&pool, org).await;
    provider.erase(&mut tx, &reference, &keys).await.unwrap();
    tx.commit().await.unwrap();
    assert!(matches!(
        current(&replacement).await,
        Err(RunnerError::Invalid)
    ));
    let erased = testing::snapshot(&pool, "assessment_submissions").await;
    let audit = testing::snapshot(&pool, "audit_logs").await;
    let erased_job = ats_core::queue::AssessmentFinalization {
        submission_id: pending,
        ..job
    };
    queue
        .run_finalization(&pool, erased_job, timeout, Some(&stage_entry))
        .await
        .unwrap();
    ats_core::assessments::jobs::sweep(&pool, org, timeout, Some(&stage_entry))
        .await
        .unwrap();
    assert_eq!(
        testing::snapshot(&pool, "assessment_submissions").await,
        erased
    );
    assert_eq!(testing::snapshot(&pool, "audit_logs").await, audit);
    let row: serde_json::Value = serde_json::from_str(
        erased
            .iter()
            .find(|row| row.contains(&pending.to_string()))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(row["answers"], json!({}));
    assert!(!row["results_erased_at"].is_null());
    assert!(row["earned_points"].is_null());
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let erased: bool = sqlx::query_scalar(
        "SELECT status='timed_out' AND cancel_reason IS NULL AND earned_points IS NULL AND progression='erased'
        AND answers='{}' AND answers_saved_at IS NULL AND results_erased_at IS NOT NULL
        FROM assessment_submissions WHERE organization_id=$1 AND business_unit_id=$2 AND id=$3",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(submission)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert!(erased);
    tx.rollback().await.unwrap();
}
