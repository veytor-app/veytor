//! Whom a confirmation attaches to, and what it does to the application (§§5.4, 5.7, 7.6).

use super::*;

/// The candidate the one confirmed submission was attached to.
async fn attached(fixture: &Fixture) -> Uuid {
    fixture
        .scalar("SELECT candidate_id FROM application_submissions WHERE candidate_id IS NOT NULL")
        .await
}

async fn holder(fixture: &Fixture, name: &str, email: &str) -> CandidateId {
    testing::insert_candidate(
        &fixture.pool,
        fixture.org,
        fixture.unit,
        fixture.actor,
        name,
        email,
        now(),
    )
    .await
}

#[tokio::test]
async fn a_created_candidate_has_no_identity_mismatch() {
    let fixture = fixture().await;
    let submission = fixture.submit("New Person", 'a').await;
    fixture
        .run(
            "UPDATE application_submissions SET submitted_contact = submitted_contact ||
                 '{\"phone\": \"+14155550100\",
                   \"linkedin_url\": \"https://www.linkedin.com/in/new-person\"}'::jsonb",
        )
        .await;
    let proof = fixture.session(submission).await;

    fixture.confirm(&proof, submission).await.unwrap();

    let mismatch: Vec<String> = fixture
        .scalar("SELECT identity_mismatch FROM application_submissions")
        .await;
    assert!(mismatch.is_empty(), "{mismatch:?}");
}

#[tokio::test]
async fn staff_creating_the_email_during_a_confirmation_turn_it_into_an_attachment() {
    let fixture = fixture().await;
    let submission = fixture.submit("New Person", 'a').await;
    let proof = fixture.session(submission).await;
    // The confirmation has found no holder when it waits for the job.
    let (held, pid) = hold(&fixture, "SELECT 1 FROM jobs FOR UPDATE").await;

    let (result, staff) = tokio::join!(fixture.confirm(&proof, submission), async {
        until_waiters_on(&fixture.pool, pid, 1).await;
        let staff = holder(&fixture, "Staff Record", EMAIL).await;
        held.commit().await.unwrap();
        staff
    });

    result.unwrap();
    assert_eq!(attached(&fixture).await, staff.as_uuid());
    let holders: i64 = fixture
        .scalar(&format!(
            "SELECT count(*) FROM candidates WHERE email = '{EMAIL}'"
        ))
        .await;
    assert_eq!(holders, 1);
    assert_eq!(fixture.count("candidate_documents").await, 1);
}

#[tokio::test]
async fn an_email_moved_to_another_candidate_attaches_to_its_holder_at_confirmation() {
    let (fixture, submission, proof) = pending(SessionKind::Confirmation).await;
    let before: Uuid = fixture.scalar("SELECT id FROM candidates").await;
    fixture
        .run("UPDATE candidates SET email = 'moved@example.test'")
        .await;
    let after = holder(&fixture, "New Holder", "existing@example.test").await;

    fixture.confirm(&proof, submission).await.unwrap();

    assert_eq!(attached(&fixture).await, after.as_uuid());
    let previous: i64 = fixture
        .scalar(&format!(
            "SELECT count(*) FROM candidate_documents WHERE candidate_id = '{before}'"
        ))
        .await;
    assert_eq!(previous, 0);
}

#[tokio::test]
async fn a_portal_session_issued_before_staff_correct_the_email_reaches_nothing() {
    let (fixture, submission, proof) = pending(SessionKind::Portal).await;
    let consent = ticked(&fixture, Purpose::TalentPool).await;
    fixture
        .run(&format!(
            "UPDATE application_submissions SET pending_consents = '{}'::jsonb",
            serde_json::to_string(&[consent]).unwrap()
        ))
        .await;
    fixture
        .run("UPDATE candidates SET email = 'corrected@example.test'")
        .await;

    let listed = session::list(&fixture.pool, &fixture.keys, &proof, fixture.clock_now())
        .await
        .unwrap();
    let refused = fixture.confirm(&proof, submission).await;

    assert!(listed.is_none());
    assert!(
        matches!(refused, Err(ConfirmError::Unauthenticated)),
        "{refused:?}"
    );
    assert_nothing_confirmed(&fixture).await;
}

#[tokio::test]
async fn a_disqualifying_answer_flags_the_application_and_a_later_clean_one_keeps_it() {
    let fixture = fixture().await;
    let question = KnockoutQuestion {
        id: Uuid::new_v4(),
        question: "Can you work on site?".to_owned(),
        disqualifying_answer: DisqualifyingAnswer::No,
    };
    fixture
        .run(&format!(
            "UPDATE jobs SET knockout_questions = '{}'::jsonb",
            serde_json::to_string(std::slice::from_ref(&question)).unwrap()
        ))
        .await;
    let flagged = fixture
        .submit_with(
            EMAIL,
            "New Person",
            'a',
            std::slice::from_ref(&question),
            Vec::new(),
        )
        .await;
    let proof = fixture.session(flagged).await;
    fixture.confirm(&proof, flagged).await.unwrap();
    let count = "SELECT count(*) FROM applications
                 WHERE source = 'career_site' AND knockout_flagged";
    assert_eq!(fixture.scalar::<i64>(count).await, 1);

    fixture
        .run("UPDATE jobs SET knockout_questions = '[]'")
        .await;
    let clean = fixture.submit("New Person", 'b').await;
    fixture.confirm(&proof, clean).await.unwrap();

    assert_eq!(fixture.scalar::<i64>(count).await, 1);
}

#[tokio::test]
async fn the_first_stage_automation_is_enqueued_at_confirmation_only_and_activity_moves() {
    const TASKS: &str =
        "SELECT count(*) FROM underway.task WHERE task_queue_name = 'pipeline.stage_entry'";
    let fixture = fixture().await;
    // A candidate the unit already holds, with no application to the job.
    holder(&fixture, "Second Person", "second@example.test").await;
    let before: i64 = fixture.scalar(TASKS).await;
    let activity = "SELECT (extract(epoch FROM last_activity_at))::bigint FROM candidates
                    WHERE email = 'second@example.test'";
    let retention = "SELECT (extract(epoch FROM retention_until))::bigint FROM candidates
                     WHERE email = 'second@example.test'";
    let (active, retained): (i64, i64) = (
        fixture.scalar(activity).await,
        fixture.scalar(retention).await,
    );
    fixture.clock.advance(Duration::from_secs(3600));
    let submission = fixture
        .submit_with("second@example.test", "Second Person", 'b', &[], Vec::new())
        .await;
    assert_eq!(fixture.scalar::<i64>(TASKS).await, before);
    assert_eq!(fixture.scalar::<i64>(activity).await, active);
    let proof = fixture.session(submission).await;

    fixture.confirm(&proof, submission).await.unwrap();
    fixture.confirm(&proof, submission).await.unwrap();

    assert_eq!(fixture.scalar::<i64>(TASKS).await, before + 1);
    assert!(fixture.scalar::<i64>(activity).await > active);
    assert!(fixture.scalar::<i64>(retention).await > retained);
    let source: String = fixture
        .scalar("SELECT details ->> 'source' FROM audit_logs WHERE action = 'application.created'")
        .await;
    assert_eq!(source, "career_site");
}
