//! The stored ranking state (ADR 0016 A11): after any change, the list, the reasons and the count
//! equal the full current-evaluation rule.

use ats_core::ai::EmbeddingSupport;
use ats_core::db::DbError;
use ats_core::fit::MatchWeights;
use ats_core::fit::ranking::{self, RankingQuery, UnscoredReason};
use ats_core::ids::JobId;
use ats_core::privacy::erasure::{Erasure, Requester};
use ats_core::resumes::location::{AddressBackoff, record_addresses, record_unchecked_addresses};
use proptest::prelude::*;

use super::*;

impl Fixture {
    /// Writes what the intake and the key change write for a document that carries an address.
    pub(super) async fn record_addresses(&self) {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        record_addresses(&mut tx, &self.jobs.keys, self.unit, self.candidate)
            .await
            .expect("record");
        tx.commit().await.unwrap();
    }

    /// The stored state answers as the full rule does, and so does the ranked list, at `at`.
    async fn assert_stored_equals_full_rule(&self, at: Timestamp, context: &str) {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let support = self
            .jobs
            .gateway
            .embedding_support(&mut tx, false)
            .await
            .expect("support");
        drop(tx);
        self.assert_equals_full_rule_under(&support, at, context)
            .await;
        if let EmbeddingSupport::Configured(configuration) = &support {
            self.assert_equals_full_rule_under(
                &EmbeddingSupport::Unusable(configuration.clone()),
                at,
                &format!("{context}, key cannot be used"),
            )
            .await;
        }
        self.assert_equals_full_rule_under(
            &EmbeddingSupport::NotConfigured,
            at,
            &format!("{context}, provider not configured"),
        )
        .await;
    }

    async fn assert_equals_full_rule_under(
        &self,
        support: &EmbeddingSupport,
        at: Timestamp,
        context: &str,
    ) {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let job = JobId::from_uuid(self.job);
        let compared = ranking::differences(&mut tx, &self.jobs.keys, support, self.unit, job, at)
            .await
            .expect("differences");
        assert!(
            compared.different.is_empty(),
            "stored rows differ {context}"
        );

        let full = read::standings(
            &mut tx,
            &self.jobs.keys,
            support,
            self.unit,
            &[self.application],
            at,
        )
        .await
        .expect("standings");
        let query = RankingQuery {
            weights: None,
            stage: None,
            cursor: None,
            not_scored_cursor: None,
            limit: 50,
        };
        let listed = ranking::ranking(
            &mut tx,
            &self.jobs.keys,
            support,
            self.unit,
            job,
            &query,
            at,
        )
        .await
        .expect("ranking")
        .expect("the job")
        .expect("no preview");
        let preview = RankingQuery {
            weights: Some(MatchWeights {
                overall_skill: 50,
                recent_skill: 50,
                seniority: 0,
            }),
            ..query
        };
        let previewed = ranking::ranking(
            &mut tx,
            &self.jobs.keys,
            support,
            self.unit,
            job,
            &preview,
            at,
        )
        .await
        .expect("ranking")
        .expect("the job")
        .expect("valid weights");
        let scored: Vec<Uuid> = listed.items.iter().map(|item| item.application).collect();
        let unscored: Vec<(Uuid, Reason)> = listed
            .not_scored
            .iter()
            .filter_map(|item| match item.reason {
                UnscoredReason::Standing(reason) => Some((item.application, reason)),
                UnscoredReason::NoActiveComponent => None,
            })
            .collect();
        let (want_scored, want_unscored, want_pending) = match full.get(&self.application) {
            Some(Standing::Scored { .. }) => (vec![self.application], vec![], 0),
            Some(Standing::Pending(_)) => (vec![], vec![], 1),
            Some(Standing::NotScored(reason)) => (vec![], vec![(self.application, *reason)], 0),
            None => (vec![], vec![(self.application, Reason::NoConsent)], 0),
        };
        assert_eq!(scored, want_scored, "items {context}");
        let in_preview: Vec<Uuid> = previewed
            .items
            .iter()
            .map(|item| item.application)
            .collect();
        assert_eq!(in_preview, want_scored, "preview items {context}");
        assert_eq!(
            previewed.pending_count, want_pending,
            "preview pending_count {context}"
        );
        assert_eq!(unscored, want_unscored, "not_scored {context}");
        assert_eq!(
            listed.pending_count, want_pending,
            "pending_count {context}"
        );
    }

    /// Changes a column of the state row by hand, and returns what the comparison reports and
    /// how many applications the list ranks.
    async fn damage(&self, set: &str) -> (Vec<Uuid>, usize) {
        self.run(&format!(
            "UPDATE application_ranking_states SET {set} WHERE application_id = '{}'",
            self.application
        ))
        .await;
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let support = self
            .jobs
            .gateway
            .embedding_support(&mut tx, false)
            .await
            .expect("support");
        let job = JobId::from_uuid(self.job);
        let compared =
            ranking::differences(&mut tx, &self.jobs.keys, &support, self.unit, job, self.now)
                .await
                .expect("differences");
        let query = RankingQuery {
            weights: None,
            stage: None,
            cursor: None,
            not_scored_cursor: None,
            limit: 50,
        };
        let listed = ranking::ranking(
            &mut tx,
            &self.jobs.keys,
            &support,
            self.unit,
            job,
            &query,
            self.now,
        )
        .await
        .expect("ranking")
        .expect("the job")
        .expect("no preview");
        (compared.different, listed.items.len())
    }

    /// Changes a column of the state row by hand, and returns the list's pending count.
    async fn pending_after(&self, set: &str) -> u64 {
        self.run(&format!(
            "UPDATE application_ranking_states SET {set} WHERE application_id = '{}'",
            self.application
        ))
        .await;
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let support = self
            .jobs
            .gateway
            .embedding_support(&mut tx, false)
            .await
            .expect("support");
        let query = RankingQuery {
            weights: None,
            stage: None,
            cursor: None,
            not_scored_cursor: None,
            limit: 50,
        };
        ranking::ranking(
            &mut tx,
            &self.jobs.keys,
            &support,
            self.unit,
            JobId::from_uuid(self.job),
            &query,
            self.now,
        )
        .await
        .expect("ranking")
        .expect("the job")
        .expect("no preview")
        .pending_count
    }

    /// A vector of the job's criterion in another space of the configured model.
    async fn add_embedding_space(&self, dimensions: usize) {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let EmbeddingSupport::Configured(configured) = self
            .jobs
            .gateway
            .embedding_support(&mut tx, false)
            .await
            .expect("support")
        else {
            panic!("the fake provider embeds");
        };
        drop(tx);
        let digest = configured.digest(dimensions);
        let vector = format!("[{}]", vec!["1"; dimensions].join(","));
        self.run(&format!(
            "INSERT INTO job_criterion_embeddings (organization_id, business_unit_id, job_id,
                 criterion_id, text_digest, provider, model, dimensions, config_digest, embedding)
             SELECT organization_id, business_unit_id, job_id, criterion_id, text_digest,
                 provider, model || '-{dimensions}', {dimensions}, '{digest}', '{vector}'
             FROM job_criterion_embeddings LIMIT 1"
        ))
        .await;
    }

    async fn state(&self, columns: &str) -> String {
        self.sql(&format!(
            "SELECT row_to_json(r)::text FROM (SELECT {columns} FROM application_ranking_states
             WHERE application_id = '{}') r",
            self.application
        ))
        .await
    }

    async fn purge(&self) {
        let files = tempfile::tempdir().expect("a directory");
        ResumeJobs {
            pool: self.pool.clone(),
            keys: self.jobs.keys.clone(),
            gateway: self.jobs.gateway.clone(),
            queue: self.jobs.queue.clone(),
            extractor: Arc::new(NoText),
            images: Arc::new(NoImage),
            store: Some(Arc::new(LocalFsObjectStore::new(
                files.path().to_owned(),
                Secret::new(vec![7; 32]),
                1 << 20,
                self.jobs.clock.clone(),
            ))),
            clock: self.jobs.clock.clone(),
            lock_timeout: Duration::from_secs(10),
        }
        .purge(ats_core::queue::PurgeAiDerivedInput {
            organization_id: self.org.as_uuid(),
            business_unit_id: self.unit.as_uuid(),
            candidate_id: self.candidate.as_uuid(),
        })
        .await
        .expect("purge");
    }

    async fn erase(&self) {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        Erasure::new(self.pool.clone(), self.jobs.keys.clone())
            .erase(
                &mut tx,
                &CandidateRef {
                    business_unit_id: self.unit,
                    candidate_id: self.candidate,
                    at: self.now,
                },
                Requester::Staff(self.owner),
                None,
            )
            .await
            .expect("erase");
        tx.commit().await.unwrap();
    }
}

/// The columns that copy an evaluation.
const COPIED: &str = "eval_parse_id, eval_grant_id, eval_settings_version, eval_criteria_digest,
    eval_config_digest, overall_skill_sim, recent_skill_sim, seniority_fit, fit_raw, score_halves";

fn assert_no_copied_value(row: &str) {
    let row: Value = serde_json::from_str(row).unwrap();
    for (column, value) in row.as_object().unwrap() {
        assert!(value.is_null(), "{column} is {value}");
    }
}

#[derive(Debug, Clone, Copy)]
enum Step {
    Grant,
    ExpiringGrant,
    Withdraw,
    Purge,
    Upload,
    Email { current: bool },
    Parse,
    FailParse,
    Evaluate,
    FailEvaluation,
    ChangeAddress(bool),
    SaveSettings,
    ChangeCriteria(bool),
    ScheduleErasure(bool),
    RaiseMinimumNotice,
    Clock,
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        3 => Just(Step::Grant),
        1 => Just(Step::ExpiringGrant),
        1 => Just(Step::Withdraw),
        1 => Just(Step::Purge),
        2 => Just(Step::Upload),
        1 => any::<bool>().prop_map(|current| Step::Email { current }),
        3 => Just(Step::Parse),
        1 => Just(Step::FailParse),
        4 => Just(Step::Evaluate),
        1 => Just(Step::FailEvaluation),
        1 => any::<bool>().prop_map(Step::ChangeAddress),
        1 => Just(Step::SaveSettings),
        1 => any::<bool>().prop_map(Step::ChangeCriteria),
        1 => any::<bool>().prop_map(Step::ScheduleErasure),
        1 => Just(Step::RaiseMinimumNotice),
        1 => Just(Step::Clock),
    ]
}

/// What the steps of one case have built up.
#[derive(Default)]
struct World {
    grant: Option<Uuid>,
    document: Option<Uuid>,
    later: Duration,
}

async fn apply(f: &Fixture, world: &mut World, step: Step) {
    let at = f.now + world.later;
    match step {
        Step::Grant => world.grant = Some(f.grant(ConsentAction::Granted).await),
        Step::ExpiringGrant => {
            let expires = at + Duration::from_secs(3600);
            let record = append_consent(
                &f.pool,
                f.org,
                f.unit,
                f.candidate,
                Purpose::AiScoring,
                ConsentAction::Granted,
                1,
                Some(expires),
                at,
            )
            .await;
            world.grant = Some(record.id.as_uuid());
        }
        Step::Withdraw => {
            f.grant(ConsentAction::Withdrawn).await;
        }
        Step::Purge => f.purge().await,
        Step::Upload => world.document = Some(f.document(f.application, None).await),
        Step::Email { current } => {
            let sender = if current {
                "ana@acme.test"
            } else {
                "old@acme.test"
            };
            world.document = Some(f.document(f.application, Some(sender)).await);
        }
        Step::Parse => {
            if let (Some(document), Some(grant)) = (world.document, world.grant) {
                f.parse(document, grant, &["Rust"]).await;
            }
        }
        Step::FailParse => {
            if let Some(document) = world.document {
                f.run(&format!(
                    "UPDATE resume_parses SET status = 'failed', failure_code = 'no_text',
                         parsed_profile_json = NULL WHERE document_id = '{document}'"
                ))
                .await;
            }
        }
        // A failure scripted while there was nothing to evaluate is still queued, so a run may
        // ask for a retry.
        Step::Evaluate => {
            let _ = f.jobs.evaluate(f.input(f.application)).await;
        }
        Step::FailEvaluation => {
            for _ in 0..3 {
                f.fake.script_embed_failure(LlmError::ProviderUnavailable);
            }
            let _ = f.jobs.evaluate(f.input(f.application)).await;
        }
        Step::ChangeAddress(old) => {
            let email = if old {
                "old@acme.test"
            } else {
                "ana@acme.test"
            };
            f.run(&format!(
                "UPDATE candidates SET email = '{email}' WHERE id = '{}'",
                f.candidate.as_uuid()
            ))
            .await;
            f.record_addresses().await;
        }
        Step::SaveSettings => {
            f.run(&format!(
                "UPDATE jobs SET match_settings_version = match_settings_version + 1
                 WHERE id = '{}'",
                f.job
            ))
            .await;
        }
        Step::ChangeCriteria(none) => {
            if none {
                f.criteria(&[]).await;
            } else {
                f.criteria(&[("Rust", 100)]).await;
            }
        }
        Step::ScheduleErasure(scheduled) => {
            f.run(&format!(
                "DELETE FROM privacy_requests WHERE candidate_id = '{}'",
                f.candidate.as_uuid()
            ))
            .await;
            if scheduled {
                f.run(&format!(
                    "INSERT INTO privacy_requests (id, organization_id, business_unit_id,
                         candidate_id, kind, status, requested_by, due_at, execute_after,
                         created_at)
                     VALUES (gen_random_uuid(), '{}', '{}', '{}', 'erasure', 'scheduled', 'staff',
                         now(), now(), now())",
                    f.org.as_uuid(),
                    f.unit.as_uuid(),
                    f.candidate.as_uuid()
                ))
                .await;
            }
        }
        Step::RaiseMinimumNotice => {
            f.run(
                "INSERT INTO consent_notice_minimums (country_code, purpose, min_version)
                 SELECT country_code, 'ai_scoring', 2 FROM business_units
                 ON CONFLICT (country_code, purpose) DO NOTHING",
            )
            .await;
        }
        Step::Clock => world.later += Duration::from_secs(7200),
    }
}

#[test]
fn the_stored_state_equals_the_full_rule_after_every_step() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut runner = TestRunner::new(Config {
        cases: 48,
        ..Config::default()
    });
    runner
        .run(&proptest::collection::vec(step(), 1..24), |steps| {
            runtime.block_on(async {
                let f = fixture().await;
                let mut world = World::default();
                for (index, step) in steps.iter().enumerate() {
                    apply(&f, &mut world, *step).await;
                    let context = format!("after step {index} of {steps:?}");
                    f.assert_stored_equals_full_rule(f.now + world.later, &context)
                        .await;
                }
            });
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn an_expired_grant_stops_counting_as_scored_with_no_write() {
    let f = fixture().await;
    let expires = f.now + Duration::from_secs(3600);
    let grant = append_consent(
        &f.pool,
        f.org,
        f.unit,
        f.candidate,
        Purpose::AiScoring,
        ConsentAction::Granted,
        1,
        Some(expires),
        f.now,
    )
    .await
    .id
    .as_uuid();
    let document = f.document(f.application, None).await;
    f.parse(document, grant, &["Rust"]).await;
    f.evaluate().await;
    let written = f
        .state("application_id, (SELECT xmin::text FROM application_ranking_states) AS version")
        .await;
    f.assert_stored_equals_full_rule(f.now, "before the expiry")
        .await;
    f.assert_stored_equals_full_rule(expires, "at the expiry")
        .await;
    assert_eq!(
        f.state("application_id, (SELECT xmin::text FROM application_ranking_states) AS version")
            .await,
        written
    );
}

#[tokio::test]
async fn a_copied_value_that_differs_is_reported_and_a_wrong_score_is_not_listed() {
    for (set, listed) in [
        ("overall_skill_sim = (overall_skill_sim + 1) % 1001", 1),
        ("recent_skill_sim = (recent_skill_sim + 1) % 1001", 1),
        ("seniority_fit = 1", 1),
        ("fit_raw = (fit_raw + 1) % 1001", 1),
        (
            "application_created_at = application_created_at + interval '1 second'",
            1,
        ),
        ("score_halves = (score_halves + 1) % 11", 0),
    ] {
        let f = fixture().await;
        f.ready(&["Rust"]).await;
        f.evaluate().await;
        assert_eq!(
            f.damage(set).await,
            (vec![f.application], listed),
            "after {set}"
        );
    }
}

#[tokio::test]
async fn pending_and_scored_rows_follow_the_job_and_the_embedding_spaces() {
    let f = fixture().await;
    f.ready(&["Rust"]).await;
    f.evaluate().await;
    f.assert_stored_equals_full_rule(f.now, "scored").await;

    f.add_embedding_space(3).await;
    f.add_embedding_space(5).await;
    f.assert_stored_equals_full_rule(f.now, "with three spaces")
        .await;

    // The last attempt failed on a row whose facts are complete.
    f.run("UPDATE jobs SET match_settings_version = match_settings_version + 1")
        .await;
    f.assert_stored_equals_full_rule(f.now, "settings saved")
        .await;
    for _ in 0..3 {
        f.fake.script_embed_failure(LlmError::ProviderUnavailable);
    }
    let _ = f.jobs.evaluate(f.input(f.application)).await;
    f.assert_stored_equals_full_rule(f.now, "failed on a settled row")
        .await;

    f.run("DELETE FROM job_criterion_embeddings").await;
    f.assert_stored_equals_full_rule(f.now, "with no space")
        .await;
    f.criteria(&[]).await;
    f.assert_stored_equals_full_rule(f.now, "with no criteria")
        .await;
}

#[tokio::test]
async fn a_settled_row_on_either_side_of_the_jobs_values_is_pending() {
    for set in [
        "eval_settings_version = eval_settings_version - 1",
        "eval_settings_version = eval_settings_version + 1",
        "eval_criteria_digest = decode(repeat('00', 32), 'hex')",
        "eval_criteria_digest = decode(repeat('ff', 32), 'hex')",
        "eval_config_digest = repeat('0', 64)",
        "eval_config_digest = repeat('f', 64)",
    ] {
        let f = fixture().await;
        f.ready(&["Rust"]).await;
        f.evaluate().await;
        assert_eq!(f.pending_after(set).await, 1, "after {set}");
    }
}

#[tokio::test]
async fn a_stage_move_writes_no_state_row() {
    let f = fixture().await;
    f.ready(&["Rust"]).await;
    f.evaluate().await;
    let version = |f: &Fixture| {
        format!(
            "SELECT xmin::text FROM application_ranking_states WHERE application_id = '{}'",
            f.application
        )
    };
    let before: String = f.sql(&version(&f)).await;
    f.run(&format!(
        "UPDATE applications SET revision = revision + 1, current_stage_id =
             (SELECT s.id FROM pipeline_stages s WHERE s.job_id = applications.job_id
              AND s.default_key = 'interview')
         WHERE id = '{}'",
        f.application
    ))
    .await;
    assert_eq!(f.sql::<String>(&version(&f)).await, before);
}

#[tokio::test]
async fn two_writers_of_one_candidate_leave_the_state_of_both() {
    let f = fixture().await;
    let (_, document, _) = f.ready(&["Rust"]).await;
    f.evaluate().await;

    // The first writer changes the parse and stays open; the second takes the evaluation away.
    let mut first = f.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *first)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE resume_parses SET status = 'failed', failure_code = 'no_text',
             parsed_profile_json = NULL WHERE document_id = $1",
    )
    .bind(document)
    .execute(&mut *first)
    .await
    .unwrap();
    let second = f.run("DELETE FROM application_fit_evaluations");
    let commit = async {
        until_a_lock_waits(&f).await;
        first.commit().await.unwrap();
    };
    tokio::join!(second, commit);

    let row: Value = serde_json::from_str(&f.state("parse_status, fit_raw").await).unwrap();
    assert_eq!(row, json!({ "parse_status": "failed", "fit_raw": null }));
}

#[tokio::test]
async fn a_withdrawal_and_its_purge_and_an_erasure_leave_no_copied_value() {
    let f = fixture().await;
    f.ready(&["Rust"]).await;
    f.evaluate().await;
    f.grant(ConsentAction::Withdrawn).await;
    f.purge().await;
    assert_no_copied_value(&f.state(COPIED).await);

    f.ready(&["Rust"]).await;
    f.evaluate().await;
    // Past every legal hold, so the erasure runs now rather than being scheduled.
    f.run("UPDATE candidates SET last_activity_at = '2000-01-01'")
        .await;
    // The shared helper's keys are not ones an erasure accepts.
    f.run("UPDATE candidate_documents SET object_key = replace(object_key, 'org/', 'orgs/')")
        .await;
    f.erase().await;
    assert_eq!(f.scores().await, 0, "the erasure deleted the score");
    assert_no_copied_value(&f.state(COPIED).await);
    assert_no_copied_value(&f.state("grant_id, document_id, parse_id").await);
    f.assert_stored_equals_full_rule(f.now, "after the erasure")
        .await;
}

#[tokio::test]
async fn an_address_that_nothing_checked_ranks_nothing_until_the_task_fills_it() {
    let f = fixture().await;
    let grant = f.grant(ConsentAction::Granted).await;
    let document = f.document(f.application, Some("ana@acme.test")).await;
    f.parse(document, grant, &["Rust"]).await;
    f.evaluate().await;
    // As a row from before the column, or one the rebuild cleared.
    f.run("UPDATE candidate_documents SET under_previous_address = NULL")
        .await;
    assert!(f.state("document_id").await.contains("null"));

    let filled = record_unchecked_addresses(
        &f.pool,
        &f.jobs.keys,
        10,
        &mut AddressBackoff::default(),
        f.now,
    )
    .await
    .expect("fill");

    assert_eq!(filled, 1);
    f.assert_stored_equals_full_rule(f.now, "after the task")
        .await;
    assert_eq!(
        record_unchecked_addresses(
            &f.pool,
            &f.jobs.keys,
            10,
            &mut AddressBackoff::default(),
            f.now
        )
        .await
        .expect("fill"),
        0
    );
}

/// Two candidates whose resume address nothing has checked. Returns them in the check's order.
async fn two_unchecked_candidates(f: &Fixture) -> [Uuid; 2] {
    f.document(f.application, Some("ana@acme.test")).await;
    let email = "bia@acme.test";
    let other =
        testing::insert_candidate(&f.pool, f.org, f.unit, f.owner, "Bia", email, f.now).await;
    let application = Uuid::new_v4();
    f.run(&format!(
        "INSERT INTO applications
         SELECT (jsonb_populate_record(a, jsonb_build_object('id', '{application}',
             'candidate_id', '{}'))).* FROM applications a WHERE a.id = '{}'",
        other.as_uuid(),
        f.application
    ))
    .await;
    f.run(&format!(
        "INSERT INTO candidate_documents (id, organization_id, business_unit_id,
             candidate_id, application_id, kind, object_key, content_kind, size_bytes,
             sha256, created_at, channel, review_status, sender_key_digest)
         SELECT gen_random_uuid(), organization_id, business_unit_id, '{}', '{application}',
             kind, object_key || '-2', content_kind, size_bytes, repeat('a', 64), created_at,
             channel, review_status, sender_key_digest
         FROM candidate_documents",
        other.as_uuid(),
    ))
    .await;
    f.run("UPDATE candidate_documents SET under_previous_address = NULL")
        .await;
    let mut candidates = [f.candidate.as_uuid(), other.as_uuid()];
    candidates.sort();
    candidates
}

/// Makes the address check fail for the rows that `condition` names.
async fn refuse_address(f: &Fixture, condition: &str) {
    sqlx::raw_sql(&format!(
        "CREATE FUNCTION refuse_address() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN RAISE EXCEPTION 'refused'; END $$;
         CREATE TRIGGER refuse_address BEFORE UPDATE OF under_previous_address
             ON candidate_documents FOR EACH ROW WHEN ({condition})
             EXECUTE FUNCTION refuse_address()"
    ))
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn unchecked(f: &Fixture) -> i64 {
    f.count("candidate_documents WHERE under_previous_address IS NULL")
        .await
}

/// Holds the candidate's row the way a writer of the candidate does, until it commits.
async fn lock_candidate(
    f: &Fixture,
    candidate: Uuid,
) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut writer = f.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *writer)
        .await
        .unwrap();
    sqlx::query("UPDATE candidates SET email = email WHERE id = $1")
        .bind(candidate)
        .execute(&mut *writer)
        .await
        .unwrap();
    writer
}

/// Waits for a lock wait in this test's database: every test on the server has its own.
async fn until_a_lock_waits(f: &Fixture) {
    while f
        .count("pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock'")
        .await
        == 0
    {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn failing_candidates_that_fill_a_run_do_not_hold_back_the_ones_after_them() {
    let f = fixture().await;
    let [first, _] = two_unchecked_candidates(&f).await;
    refuse_address(&f, &format!("NEW.candidate_id = '{first}'")).await;
    let mut backoff = AddressBackoff::default();

    assert_eq!(check_at(&f, &mut backoff, 1, 0).await, 0);
    // The first is due again, and the run still goes on after it.
    assert_eq!(check_at(&f, &mut backoff, 1, 1).await, 1);
    assert_eq!(unchecked(&f).await, 1);
}

#[tokio::test]
async fn a_run_stops_at_its_limit() {
    let f = fixture().await;
    two_unchecked_candidates(&f).await;

    let filled = record_unchecked_addresses(
        &f.pool,
        &f.jobs.keys,
        1,
        &mut AddressBackoff::default(),
        f.now,
    )
    .await
    .expect("fill");

    assert_eq!(filled, 1);
    assert_eq!(unchecked(&f).await, 1);
}

#[tokio::test]
async fn an_address_check_that_fills_no_candidate_ends_as_done() {
    let f = fixture().await;
    two_unchecked_candidates(&f).await;
    refuse_address(&f, "true").await;

    let filled = record_unchecked_addresses(
        &f.pool,
        &f.jobs.keys,
        10,
        &mut AddressBackoff::default(),
        f.now,
    )
    .await
    .expect("the schedule runs it again, so the queue need not");

    assert_eq!(filled, 0);
    assert_eq!(unchecked(&f).await, 2);
}

#[tokio::test]
async fn an_address_check_that_loses_the_database_ends_with_that_error() {
    let f = fixture().await;
    let [first, _] = two_unchecked_candidates(&f).await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_with((*f.pool.connect_options()).clone())
        .await
        .unwrap();
    let writer = lock_candidate(&f, first).await;

    // The pool closes while the first check waits, so the second gets no connection.
    let close = async {
        until_a_lock_waits(&f).await;
        let closed = pool.close();
        writer.commit().await.unwrap();
        closed.await;
    };
    let mut backoff = AddressBackoff::default();
    let (run, ()) = tokio::join!(
        record_unchecked_addresses(&pool, &f.jobs.keys, 10, &mut backoff, f.now),
        close
    );

    assert!(matches!(run, Err(DbError::Unavailable(_))), "{run:?}");
    assert_eq!(unchecked(&f).await, 1);
}

#[tokio::test]
async fn an_address_check_on_a_repeatable_read_database_waits_for_the_candidate() {
    let f = fixture().await;
    f.document(f.application, Some("ana@acme.test")).await;
    f.run("UPDATE candidate_documents SET under_previous_address = NULL")
        .await;
    sqlx::raw_sql(
        "DO $$ BEGIN EXECUTE format(
             'ALTER ROLE CURRENT_USER IN DATABASE %I SET default_transaction_isolation TO %L',
             current_database(), 'repeatable read'); END $$",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_with((*f.pool.connect_options()).clone())
        .await
        .unwrap();
    let default: String = sqlx::query_scalar("SHOW default_transaction_isolation")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(default, "repeatable read");
    let writer = lock_candidate(&f, f.candidate.as_uuid()).await;

    let commit = async {
        until_a_lock_waits(&f).await;
        writer.commit().await.unwrap();
    };
    let mut backoff = AddressBackoff::default();
    let (run, ()) = tokio::join!(
        record_unchecked_addresses(&pool, &f.jobs.keys, 10, &mut backoff, f.now),
        commit
    );

    assert_eq!(run.expect("fill"), 1);
    assert_eq!(unchecked(&f).await, 0);
}

#[tokio::test]
async fn a_candidate_whose_address_check_fails_does_not_stop_the_others() {
    let f = fixture().await;
    let [first, _] = two_unchecked_candidates(&f).await;
    refuse_address(&f, &format!("NEW.candidate_id = '{first}'")).await;

    let filled = record_unchecked_addresses(
        &f.pool,
        &f.jobs.keys,
        10,
        &mut AddressBackoff::default(),
        f.now,
    )
    .await
    .expect("the failure is skipped");

    assert_eq!(filled, 1);
    assert_eq!(unchecked(&f).await, 1);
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

/// The attempts the refusing trigger saw. A sequence keeps its count through a rollback.
async fn count_refusals(f: &Fixture, candidate: Uuid) {
    sqlx::raw_sql(&format!(
        "CREATE SEQUENCE address_tries;
         CREATE FUNCTION refuse_address() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN PERFORM nextval('address_tries'); RAISE EXCEPTION 'refused'; END $$;
         CREATE TRIGGER refuse_address BEFORE UPDATE OF under_previous_address
             ON candidate_documents FOR EACH ROW WHEN (NEW.candidate_id = '{candidate}')
             EXECUTE FUNCTION refuse_address()"
    ))
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn tries(f: &Fixture) -> i64 {
    f.sql("SELECT CASE WHEN is_called THEN last_value ELSE 0 END FROM address_tries")
        .await
}

async fn check_at(f: &Fixture, backoff: &mut AddressBackoff, limit: u16, minute: i64) -> usize {
    let now = f.now + jiff::SignedDuration::from_mins(minute);
    record_unchecked_addresses(&f.pool, &f.jobs.keys, limit, backoff, now)
        .await
        .expect("the run")
}

#[tokio::test]
async fn a_failing_candidate_is_tried_ever_less_often_and_filled_once_its_cause_is_gone() {
    let f = fixture().await;
    let [first, _] = two_unchecked_candidates(&f).await;
    count_refusals(&f, first).await;
    let mut backoff = AddressBackoff::default();

    let mut tried = Vec::new();
    for minute in 0..=243 {
        let before = tries(&f).await;
        check_at(&f, &mut backoff, 10, minute).await;
        if tries(&f).await > before {
            tried.push(minute);
        }
    }
    // The waits double from a minute and stop at an hour.
    assert_eq!(tried, [0, 1, 3, 7, 15, 31, 63, 123, 183, 243]);

    sqlx::raw_sql("DROP TRIGGER refuse_address ON candidate_documents")
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        check_at(&f, &mut backoff, 10, 302).await,
        0,
        "still waiting"
    );
    assert_eq!(check_at(&f, &mut backoff, 10, 303).await, 1);
    assert_eq!(unchecked(&f).await, 0);
}

#[tokio::test]
async fn a_run_with_failures_writes_one_error_line() {
    let f = fixture().await;
    two_unchecked_candidates(&f).await;
    refuse_address(&f, "true").await;
    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let mut backoff = AddressBackoff::default();

    check_at(&f, &mut backoff, 10, 0).await;
    // Both wait, so this run tries nothing and says nothing.
    check_at(&f, &mut backoff, 10, 0).await;

    let contents = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    let errors: Vec<_> = contents
        .lines()
        .filter(|line| line.contains(" ERROR "))
        .collect();
    assert_eq!(errors.len(), 1, "{contents}");
    assert!(errors[0].contains("failed=2"), "{contents}");
}

#[tokio::test]
async fn another_organization_reads_no_state_row() {
    let f = fixture().await;
    let other = testing::create_organization(&f.pool, "globex").await;
    let mut tx = f.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(other.0.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM application_ranking_states")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(rows, 0);
    assert_eq!(f.count("application_ranking_states").await, 1);
}

#[tokio::test]
async fn a_key_that_cannot_be_used_keeps_scored_stale_and_failed_rows_in_the_ranking() {
    let f = fixture().await;
    f.scored().await;
    f.assert_stored_equals_full_rule(f.now, "scored").await;
    f.criteria(&[("Rust", 50), (CANARY, 50)]).await;
    f.assert_stored_equals_full_rule(f.now, "stale").await;
    // So that the next run has a skill call to fail.
    f.run("DELETE FROM candidate_skill_embeddings").await;
    f.fake.script_embed_failure(LlmError::AuthenticationFailed);
    f.evaluate().await;
    assert_eq!(
        f.standing().await,
        Standing::NotScored(Reason::EvaluationFailed)
    );
    f.assert_stored_equals_full_rule(f.now, "finally failed")
        .await;
}
