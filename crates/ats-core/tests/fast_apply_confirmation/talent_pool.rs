//! The confirmation of a talent pool submission, one without a job (career-builder-v2 §5.4,
//! acceptance criterion 8), and every reader of a submission that must take it.

use ats_core::ids::CandidateId;
use ats_core::privacy::erasure::Erasure;
use ats_core::privacy::sweep;
use serde_json::json;

use super::*;

const DAY: Duration = Duration::from_secs(24 * 3600);
const CONFIRMED_ACTION: &str = "talent_pool.submission_confirmed";

impl Fixture {
    /// A stored talent pool submission of `email`. The public route that writes one comes with
    /// the block that shows it, so this takes an application's row and drops its job.
    async fn pool_submission(
        &self,
        email: &str,
        file: char,
        pending: Vec<PendingConsent>,
    ) -> ApplicationSubmissionId {
        let id = self
            .submit_with(email, "Pool Person", file, &[], pending)
            .await;
        self.run(&format!(
            "UPDATE application_submissions SET job_id = NULL WHERE id = '{}'",
            id.as_uuid()
        ))
        .await;
        id
    }

    async fn join_pool(&self, email: &str, file: char) -> ApplicationSubmissionId {
        let pending = vec![ticked(self, Purpose::TalentPool).await];
        self.pool_submission(email, file, pending).await
    }

    async fn confirmed_pool(&self, email: &str, file: char) -> Confirmation {
        let submission = self.join_pool(email, file).await;
        let proof = self.session(submission).await;
        self.confirm(&proof, submission).await.unwrap()
    }

    async fn dropped_reasons(&self) -> Vec<String> {
        self.scalar(
            "SELECT coalesce(array_agg(details ->> 'reason'), '{}') FROM audit_logs
             WHERE action = 'talent_pool.submission_dropped'",
        )
        .await
    }

    /// The counts of everything a confirmation can write on a candidate.
    async fn candidate_data(&self) -> [i64; 6] {
        let mut counts = [0; 6];
        for (count, table) in counts.iter_mut().zip([
            "candidates",
            "candidate_documents",
            "privacy_consents",
            "applications",
            "stage_transitions",
            "pipeline_events",
        ]) {
            *count = self.count(table).await;
        }
        counts
    }

    /// Nothing of the refused submission is left, and its upload is queued for deletion.
    async fn assert_disposed(&self) {
        for table in [
            "application_submissions",
            "application_confirmation_sessions",
            "portal_links",
            "confirmation_email_outbox",
        ] {
            assert_eq!(self.count(table).await, 0, "{table}");
        }
        assert_eq!(self.count("object_deletions").await, 1);
        assert_eq!(self.count("job_intake_drops").await, 0);
    }
}

#[tokio::test]
async fn nothing_is_on_a_candidate_before_the_confirmation_and_all_of_it_after() {
    let fixture = fixture().await;
    let before = fixture.candidate_data().await;
    let submission = fixture.join_pool(EMAIL, 'a').await;
    let proof = fixture.session(submission).await;
    assert_eq!(fixture.candidate_data().await, before);

    let confirmed = fixture.confirm(&proof, submission).await.unwrap();

    assert_eq!(confirmed.consent, ConsentResult::Granted);
    assert_eq!(confirmed.granted, [Purpose::TalentPool]);
    let [
        candidates,
        documents,
        consents,
        applications,
        transitions,
        events,
    ] = before;
    assert_eq!(
        fixture.candidate_data().await,
        [
            candidates + 1,
            documents + 1,
            consents + 1,
            applications,
            transitions,
            events
        ]
    );
    let row: bool = fixture
        .scalar(
            "SELECT bool_and(s.confirmed_at IS NOT NULL AND s.kind IS NULL
                 AND s.application_id IS NULL AND d.application_id IS NULL
                 AND d.candidate_id = s.candidate_id)
             FROM application_submissions s
             JOIN candidate_documents d ON d.id = s.document_id",
        )
        .await;
    assert!(row);
    let audited: i64 = fixture
        .scalar(&format!(
            "SELECT count(*) FROM audit_logs a JOIN application_submissions s
               ON a.subject ->> 'id' = s.candidate_id::text
             WHERE a.action = '{CONFIRMED_ACTION}'"
        ))
        .await;
    assert_eq!(audited, 1);
    let created: i64 = fixture
        .scalar("SELECT count(*) FROM audit_logs WHERE action = 'candidate.created'")
        .await;
    assert_eq!(created, 1);
    // Idempotent.
    let again = fixture.confirm(&proof, submission).await.unwrap();
    assert_eq!(again, confirmed);
    assert_eq!(fixture.count("candidate_documents").await, documents + 1);
}

#[tokio::test]
async fn a_confirmation_that_fails_at_its_last_write_leaves_nothing() {
    let fixture = fixture().await;
    let before = fixture.candidate_data().await;
    let submission = fixture.join_pool(EMAIL, 'a').await;
    let proof = fixture.session(submission).await;
    fixture
        .run(&format!(
            "ALTER TABLE audit_logs ADD CONSTRAINT refuse_talent_pool
                 CHECK (action <> '{CONFIRMED_ACTION}') NOT VALID"
        ))
        .await;

    let failed = fixture.confirm(&proof, submission).await;

    assert!(matches!(failed, Err(ConfirmError::Db(_))), "{failed:?}");
    assert_eq!(fixture.candidate_data().await, before);
    assert_eq!(fixture.count("application_submissions").await, 1);
}

#[tokio::test]
async fn without_a_grantable_talent_pool_consent_no_candidate_is_stored() {
    for case in ["not ticked", "notice changed"] {
        let fixture = fixture().await;
        let before = fixture.candidate_data().await;
        let mut pending = vec![ticked(&fixture, Purpose::AiScoring).await];
        if case == "notice changed" {
            let mut stale = ticked(&fixture, Purpose::TalentPool).await;
            stale.notice_sha256 = "0".repeat(64);
            pending.push(stale);
        }
        let submission = fixture.pool_submission(EMAIL, 'a', pending).await;
        let proof = fixture.session(submission).await;

        let refused = fixture.confirm(&proof, submission).await;

        assert!(
            matches!(refused, Err(ConfirmError::NoticeChanged)),
            "{case}: {refused:?}"
        );
        assert_eq!(fixture.candidate_data().await, before, "{case}");
        fixture.assert_disposed().await;
        assert_eq!(fixture.dropped_reasons().await, ["consent"], "{case}");
    }
}

#[tokio::test]
async fn a_scheduled_erasure_of_the_holder_refuses_the_submission() {
    let fixture = fixture().await;
    fixture
        .run(
            "INSERT INTO privacy_requests (id, organization_id, business_unit_id, candidate_id,
                 kind, status, requested_by, due_at, execute_after, created_at)
             SELECT gen_random_uuid(), organization_id, business_unit_id, id, 'erasure',
                 'scheduled', 'candidate', now(), now(), now() FROM candidates",
        )
        .await;
    let before = fixture.candidate_data().await;
    let submission = fixture.join_pool("existing@example.test", 'a').await;
    let proof = fixture.session(submission).await;

    let refused = fixture.confirm(&proof, submission).await;

    assert!(
        matches!(refused, Err(ConfirmError::NoticeChanged)),
        "{refused:?}"
    );
    assert_eq!(fixture.candidate_data().await, before);
    fixture.assert_disposed().await;
}

#[tokio::test]
async fn a_unit_archived_before_the_proof_keeps_nothing() {
    let fixture = fixture().await;
    let before = fixture.candidate_data().await;
    let submission = fixture.join_pool(EMAIL, 'a').await;
    let proof = fixture.session(submission).await;
    fixture
        .run("UPDATE business_units SET archived_at = now()")
        .await;

    let refused = fixture.confirm(&proof, submission).await;

    assert!(
        matches!(refused, Err(ConfirmError::UnitArchived)),
        "{refused:?}"
    );
    assert_eq!(fixture.candidate_data().await, before);
    fixture.assert_disposed().await;
    assert_eq!(fixture.dropped_reasons().await, ["unit_archived"]);
}

#[tokio::test]
async fn a_known_candidate_renews_the_grant_and_the_sixth_in_30_days_is_dropped() {
    let fixture = fixture().await;
    let candidates = fixture.count("candidates").await;
    for file in ['1', '2', '3', '4', '5'] {
        fixture.confirmed_pool(EMAIL, file).await;
        fixture.clock.advance(DAY);
    }
    assert_eq!(fixture.count("candidates").await, candidates + 1);
    assert_eq!(fixture.count("privacy_consents").await, 5);
    let renewed: bool = fixture
        .scalar(
            "SELECT count(DISTINCT expires_at) = 5
                 AND max(expires_at) - min(expires_at) = interval '4 days'
             FROM privacy_consents WHERE purpose = 'talent_pool'",
        )
        .await;
    assert!(renewed);
    let sixth = fixture.join_pool(EMAIL, '6').await;
    let proof = fixture.session(sixth).await;

    let refused = fixture.confirm(&proof, sixth).await;

    assert!(
        matches!(refused, Err(ConfirmError::SubmissionCap)),
        "{refused:?}"
    );
    assert_eq!(fixture.count("application_submissions").await, 5);
    assert_eq!(fixture.count("privacy_consents").await, 5);
    assert_eq!(fixture.dropped_reasons().await, ["cap"]);
    assert_eq!(fixture.count("job_intake_drops").await, 0);
    // The first one is 30 days old: there is room again.
    fixture.clock.advance(DAY * 25);
    fixture.confirmed_pool(EMAIL, '7').await;
}

#[tokio::test]
async fn an_export_lists_it_without_a_job_and_an_erasure_removes_it_and_a_waiting_one() {
    let fixture = fixture().await;
    fixture.confirmed_pool(EMAIL, 'a').await;
    let candidate = CandidateId::from_uuid(
        fixture
            .scalar("SELECT candidate_id FROM application_submissions")
            .await,
    );

    let document = fixture.export(candidate, Duration::ZERO).await.unwrap();

    let listed = &document["application_submissions"][0];
    assert_eq!(listed["job_title"], json!(null));
    assert_eq!(listed["purposes"], json!(["talent_pool"]));
    assert_eq!(document["files"][0]["kind"], "resume");

    fixture.join_pool(EMAIL, 'b').await;
    fixture.erase(candidate).await;

    assert_eq!(fixture.count("application_submissions").await, 0);
    assert_eq!(fixture.count("candidate_documents").await, 0);
    assert_eq!(fixture.count("object_deletions").await, 2);
}

#[tokio::test]
async fn an_unconfirmed_one_is_listed_without_a_job_and_purged_after_48_hours() {
    let fixture = fixture().await;
    let submission = fixture.join_pool(EMAIL, 'a').await;
    let proof = fixture.session(submission).await;
    let listing = session::list(&fixture.pool, &fixture.keys, &proof, fixture.clock_now())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(listing.items.len(), 1);
    assert!(listing.items[0].job.is_none());

    fixture.clock.advance(DAY * 3);
    let purged = ats_core::fast_apply::purge::expired(&fixture.pool, fixture.clock_now())
        .await
        .unwrap();

    assert_eq!(purged, 1);
    fixture.assert_disposed().await;
    assert_eq!(fixture.dropped_reasons().await, ["expired"]);
}

#[tokio::test]
async fn retention_keeps_the_candidate_while_the_grant_is_live_and_no_longer() {
    let fixture = fixture().await;
    fixture.confirmed_pool(EMAIL, 'a').await;
    let candidate: Uuid = fixture
        .scalar("SELECT candidate_id FROM application_submissions")
        .await;
    fixture
        .run(&format!(
            "UPDATE candidates SET retention_until = created_at + interval '1 day'
             WHERE id = '{candidate}'"
        ))
        .await;
    let erasure = Erasure::new(fixture.pool.clone(), fixture.keys.clone());
    let anonymized =
        format!("SELECT anonymized_at IS NOT NULL FROM candidates WHERE id = '{candidate}'");

    fixture.clock.advance(DAY * 365);
    sweep::sweep_organization(&erasure, fixture.org, fixture.clock_now())
        .await
        .unwrap();
    assert!(!fixture.scalar::<bool>(&anonymized).await);

    fixture.clock.advance(DAY * 400);
    sweep::sweep_organization(&erasure, fixture.org, fixture.clock_now())
        .await
        .unwrap();
    assert!(fixture.scalar::<bool>(&anonymized).await);
    assert_eq!(fixture.count("application_submissions").await, 0);
    assert_eq!(fixture.count("candidate_documents").await, 0);
}

#[tokio::test]
async fn its_email_names_no_job() {
    let fixture = fixture().await;
    fixture.join_pool(EMAIL, 'a').await;
    let mailpit = Mailpit::from_env();
    let smtp = SmtpSender::new(
        &mailpit.smtp_settings(),
        Mailbox::new("no-reply@veytor.test").unwrap(),
    )
    .unwrap();
    let sender = Arc::new(Sent {
        smtp,
        message_ids: Mutex::new(Vec::new()),
    });
    let mail = ConfirmationMail::new(
        fixture.pool.clone(),
        fixture.keys.clone(),
        sender.clone(),
        ORIGIN.to_owned(),
        Arc::new(ManualClock::new(now()).holding_every_sleep()),
        Duration::from_secs(5),
        Duration::from_secs(10),
    );

    assert_eq!(mail.drain().await.unwrap(), 1);

    let message_id = sender.message_ids.lock().unwrap()[0].clone();
    let message = mailpit
        .find_by_message_id(&message_id, Duration::from_secs(10))
        .await;
    assert!(
        message.subject.contains("talent pool"),
        "{}",
        message.subject
    );
    assert!(message.text.contains("#token="));
}

#[tokio::test]
async fn the_table_refuses_each_mix_a_talent_pool_row_cannot_hold() {
    let fixture = fixture().await;
    fixture.join_pool(EMAIL, 'a').await;
    for set in [
        "source = 'job_board'",
        "source = 'job_board', source_detail = 'board'",
        "tax_id_kind = 'cpf', tax_id_digest = sha256('x')",
        "knockout_answers = '[{}]'",
        "knockout_flagged = true",
        "contact_key_kind = 'phone', confirmation_token_sha256 = repeat('0', 64)",
        "kind = 'initial'",
        "confirmed_at = now()",
    ] {
        let mut tx = fixture.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        let refused = sqlx::query(&format!("UPDATE application_submissions SET {set}"))
            .execute(&mut *tx)
            .await;
        let code = refused
            .err()
            .and_then(|error| error.as_database_error()?.code().map(String::from));
        assert_eq!(code.as_deref(), Some("23514"), "{set}");
    }
}

/// The first statement of a unit's country change. `BR` selects another privacy pack.
const MOVE_UNIT: &str = "UPDATE business_units SET country_code = 'BR'";

/// Its second one: `recompute_retention` then locks the unit's candidates.
const LOCK_CANDIDATES: &str = "SELECT 1 FROM candidates FOR UPDATE";

#[tokio::test]
async fn a_country_change_that_commits_while_it_waits_stores_no_candidate() {
    let fixture = fixture().await;
    let before = fixture.candidate_data().await;
    let submission = fixture.join_pool(EMAIL, 'a').await;
    let proof = fixture.session(submission).await;
    let (held, pid) = hold(&fixture, MOVE_UNIT).await;

    let (result, ()) = tokio::join!(fixture.confirm(&proof, submission), async {
        until_waiters_on(&fixture.pool, pid, 1).await;
        held.commit().await.unwrap();
    });

    assert!(
        matches!(result, Err(ConfirmError::NoticeChanged)),
        "{result:?}"
    );
    assert_eq!(fixture.candidate_data().await, before);
    fixture.assert_disposed().await;
    assert_eq!(fixture.dropped_reasons().await, ["consent"]);
}

#[tokio::test]
async fn a_country_change_that_locks_the_unit_first_passes_the_confirmation_of_a_holder() {
    let fixture = fixture().await;
    let before = fixture.candidate_data().await;
    let submission = fixture.join_pool("existing@example.test", 'a').await;
    let proof = fixture.session(submission).await;
    let (mut held, pid) = hold(&fixture, MOVE_UNIT).await;

    let (result, ()) = tokio::join!(fixture.confirm(&proof, submission), async {
        until_waiters_on(&fixture.pool, pid, 1).await;
        // A deadlock would fail here or in the confirmation.
        sqlx::query(LOCK_CANDIDATES)
            .execute(&mut *held)
            .await
            .unwrap();
        held.commit().await.unwrap();
    });

    assert!(
        matches!(result, Err(ConfirmError::NoticeChanged)),
        "{result:?}"
    );
    assert_eq!(fixture.candidate_data().await, before);
    fixture.assert_disposed().await;
}

#[tokio::test]
async fn a_country_change_waits_for_the_confirmation_of_a_holder_without_deadlock() {
    let fixture = fixture().await;
    let submission = fixture.join_pool("existing@example.test", 'a').await;
    let proof = fixture.session(submission).await;
    // The documents are written after the unit and the candidate are locked.
    let (held, pid) = hold(&fixture, "LOCK TABLE candidate_documents IN SHARE MODE").await;

    let (result, (), ()) = tokio::join!(
        fixture.confirm(&proof, submission),
        async {
            until_waiters_on(&fixture.pool, pid, 1).await;
            let (mut change, _) = hold(&fixture, MOVE_UNIT).await;
            sqlx::query(LOCK_CANDIDATES)
                .execute(&mut *change)
                .await
                .unwrap();
            change.commit().await.unwrap();
        },
        async {
            until_waiters_on(&fixture.pool, pid, 2).await;
            held.commit().await.unwrap();
        }
    );

    assert_eq!(result.unwrap().granted, [Purpose::TalentPool]);
    assert_eq!(fixture.count("privacy_consents").await, 1);
}
