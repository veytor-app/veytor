//! `explain_application_fit_job` (resume matching spec §§7.7, 7.9) with scripted answers.
//! Interleavings are held by the provider's gates, never by time.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use ats_core::ai::{CredentialResolver, EmbeddingSupport, FakeStep};
use ats_core::fit::job::{ExplanationTurns, reset_claims};
use ats_core::fit::read::{self, Explanation, explanation};
use ats_core::fit::{ExplanationEvidence, ExplanationPolarity, ExplanationStatus};
use ats_core::queue::ExplainFitInput;
use ats_core::tenancy::TenantTx;

use super::*;

#[path = "explanation_sweep.rs"]
mod sweep;

const RESUME: &str = "Led the Rust services team.\n\
    Built billing   pipelines in Postgres.\n\
    Enjoys long walks on the beach.";

fn quoted(quote: &str) -> Value {
    json!({ "source_type": "resume", "page": 1, "start": 0, "end": 0, "quote": quote })
}

fn item(criterion: u128, dimension: &str, polarity: &str, citation: Value) -> Value {
    json!({
        "criterion_id": Uuid::from_u128(criterion),
        "dimension": dimension,
        "polarity": polarity,
        "statement": "statement-canary",
        "citation": citation,
    })
}

fn answer(items: &[Value]) -> String {
    json!({ "items": items }).to_string()
}

pub(super) fn one_real_quote() -> String {
    answer(&[item(
        1,
        "skill_relevance",
        "supporting",
        quoted("Led the Rust services team."),
    )])
}

impl Fixture {
    /// A scored application whose parse holds [`RESUME`].
    pub(super) async fn scored(&self) -> (Uuid, Uuid, Uuid) {
        let ready = self.ready(&["Rust"]).await;
        self.text(ready.2, RESUME).await;
        self.evaluate().await;
        ready
    }

    async fn text(&self, parse: Uuid, text: &str) {
        self.run(&format!(
            "UPDATE resume_parses SET source_text = '{text}',
                 source_text_sha256 = sha256(convert_to('{text}', 'UTF8')) WHERE id = '{parse}'"
        ))
        .await;
    }

    pub(super) async fn explain(&self) {
        self.jobs
            .explain(ExplainFitInput {
                organization_id: self.org.as_uuid(),
                business_unit_id: self.unit.as_uuid(),
                application_id: self.application,
            })
            .await
            .expect("the job");
    }

    /// The job as a task of one process runs it.
    async fn explain_in_turn(&self, turns: &ExplanationTurns) {
        let input = ExplainFitInput {
            organization_id: self.org.as_uuid(),
            business_unit_id: self.unit.as_uuid(),
            application_id: self.application,
        };
        self.jobs
            .explain_in_turn(turns, input)
            .await
            .expect("the job");
    }

    fn hold_explanation(&self) -> Gate {
        let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        self.fake.script(FakeStep::Gated {
            output: one_real_quote(),
            started: started.clone(),
            release: release.clone(),
        });
        (started, release)
    }

    /// Two tasks of the application in one process, the second started while the call of the
    /// first is held and `meanwhile` has happened.
    async fn two_tasks_at_once(&self, meanwhile: impl Future<Output = ()>) {
        let turns = ExplanationTurns::default();
        let (started, release) = self.hold_explanation();
        tokio::join!(self.explain_in_turn(&turns), async {
            started.notified().await;
            meanwhile.await;
            tokio::join!(biased; self.explain_in_turn(&turns), async {
                release.notify_one();
            });
        });
    }

    /// Runs the job while its call is held, and `meanwhile` with it.
    async fn explain_while(&self, output: String, meanwhile: impl Future<Output = ()>) {
        let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        self.fake.script(FakeStep::Gated {
            output,
            started: started.clone(),
            release: release.clone(),
        });
        tokio::join!(self.explain(), async {
            started.notified().await;
            meanwhile.await;
            release.notify_one();
        });
    }

    async fn read_explanation(&self) -> Option<Explanation> {
        let standing = self.standing().await;
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let support = self
            .jobs
            .gateway
            .embedding_support(&mut tx, false)
            .await
            .expect("support");
        explanation(
            &mut tx,
            &self.jobs.keys,
            &support,
            self.unit,
            self.application,
            standing,
            None,
            self.now,
        )
        .await
        .expect("the explanation")
    }

    pub(super) async fn status(&self) -> Option<ExplanationStatus> {
        self.read_explanation().await.map(|found| found.status)
    }

    pub(super) fn explain_requests(&self) -> usize {
        let requests = self.fake.requests();
        requests
            .iter()
            .filter(|r| r.purpose == "fit.explain")
            .count()
    }

    /// The stored explanations and the records of calls that stored none.
    async fn explain_outcomes(&self) -> (i64, i64, i64) {
        let record = |action: &str| {
            format!(
                "audit_logs WHERE action = '{action}' AND details ->> 'feature' = 'fit.explain'"
            )
        };
        (
            self.count("ai_scoring_audit_logs WHERE feature = 'fit.explain'")
                .await,
            self.count(&record("ai.failed_after_call")).await,
            self.count(&record("ai.discarded_superseded")).await,
        )
    }

    async fn evaluation_as_text(&self) -> String {
        self.sql("SELECT e::text FROM application_fit_evaluations e")
            .await
    }
}

#[tokio::test]
async fn an_explanation_stores_only_quotes_found_and_leaves_the_score_alone() {
    let f = fixture().await;
    f.criteria(&[
        ("Rust", 20),
        (CANARY, 20),
        ("Go", 20),
        ("Cobol", 20),
        ("rust", 20),
    ])
    .await;
    f.scored().await;
    assert_eq!(f.queue.take_explanations().len(), 1);
    assert_eq!(f.status().await, Some(ExplanationStatus::Pending));
    let before = f.evaluation_as_text().await;

    let transcript =
        json!({ "source_type": "transcript", "start_ms": 0, "end_ms": 1, "quote": "Led the Rust" });
    f.fake.script(FakeStep::Respond(answer(&[
        item(
            1,
            "skill_relevance",
            "supporting",
            quoted("Led the Rust services team."),
        ),
        item(
            1,
            "experience_relevance",
            "supporting",
            quoted("Built billing pipelines in Postgres."),
        ),
        item(
            2,
            "skill_relevance",
            "contradicting",
            quoted("Never wrote any code at all."),
        ),
        item(
            2,
            "experience_relevance",
            "supporting",
            quoted("Managed a fleet of clusters at Globex."),
        ),
        item(3, "skill_relevance", "supporting", transcript),
        item(5, "skill_relevance", "missing", Value::Null),
        item(4, "skill_relevance", "missing", Value::Null),
    ])));
    f.explain().await;

    let found = f.read_explanation().await.expect("stored");
    assert_eq!(found.status, ExplanationStatus::Succeeded);
    // The missing claim about a matched skill is dropped, and counted with the three quotes
    // that are not in this resume.
    assert_eq!((found.items.len(), found.downgraded_count), (6, 4));
    assert_eq!(found.provider.as_deref(), Some("fake"));
    let clickable: Vec<&str> = found
        .items
        .iter()
        .filter_map(|item| match &item.citation {
            Some(ats_core::fit::Citation::Resume { quote, .. }) => Some(quote.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        clickable,
        [
            "Led the Rust services team.",
            "Built billing   pipelines in Postgres."
        ]
    );
    let unverified = &found.items[2];
    assert_eq!(unverified.polarity, ExplanationPolarity::Unverified);
    assert_eq!(found.items[5].evidence, ExplanationEvidence::None);

    assert_eq!(f.evaluation_as_text().await, before);
    let requests = f.fake.requests();
    let content = &requests.last().expect("a request").content;
    for absent in ["score", "similarity", "weight"] {
        assert!(!content.contains(absent), "{absent}");
    }
    let weights: String = f
        .sql("SELECT weights FROM ai_scoring_audit_logs WHERE feature = 'fit.explain'")
        .await;
    assert!(!weights.contains("canary"), "{weights}");
    let outcome: String = f
        .sql(
            "SELECT p.outcome FROM ai_audit_payloads p JOIN ai_scoring_audit_logs l
             ON l.id = p.entry_id WHERE l.feature = 'fit.explain'",
        )
        .await;
    let outcome: Value = serde_json::from_str(&outcome).unwrap();
    assert_eq!(outcome["criteria"][Uuid::from_u128(2).to_string()], CANARY);
    assert!(outcome["resume_parse_id"].is_string());
    assert_eq!(f.explain_outcomes().await, (1, 0, 0));
}

#[tokio::test]
async fn a_quote_found_says_where_it_is_not_that_it_supports_the_claim() {
    let f = fixture().await;
    f.scored().await;
    f.fake.script(FakeStep::Respond(answer(&[item(
        1,
        "skill_relevance",
        "contradicting",
        quoted("Enjoys long walks on the beach."),
    )])));
    f.explain().await;
    let found = f.read_explanation().await.expect("stored");
    assert_eq!(found.items[0].polarity, ExplanationPolarity::Contradicting);
    assert_ne!(found.items[0].evidence, ExplanationEvidence::Unverified);
}

#[tokio::test]
async fn a_changed_description_is_explained_again_and_changed_settings_are_not() {
    let f = fixture().await;
    f.scored().await;
    f.fake.script(FakeStep::Respond(one_real_quote()));
    f.explain().await;
    f.explain().await;
    assert_eq!(f.explain_requests(), 1);

    f.run(&format!(
        "UPDATE jobs SET match_settings_version = 2 WHERE id = '{}'",
        f.job
    ))
    .await;
    assert_eq!(f.status().await, Some(ExplanationStatus::Succeeded));

    f.evaluate().await;
    f.run(&format!(
        "UPDATE jobs SET description = 'A new description' WHERE id = '{}'",
        f.job
    ))
    .await;
    // The score is still current, so the stale explanation is pending, never served.
    let found = f.read_explanation().await.expect("pending");
    assert_eq!(found.status, ExplanationStatus::Pending);
    assert!(found.items.is_empty());
    f.queue.take_explanations();
    f.jobs
        .reevaluate(ReevaluateFitInput {
            organization_id: f.org.as_uuid(),
            business_unit_id: f.unit.as_uuid(),
            job_id: f.job,
        })
        .await
        .expect("the job");
    assert_eq!(f.queue.take_explanations().len(), 1);
    f.fake.script(FakeStep::Respond(one_real_quote()));
    f.explain().await;
    assert_eq!(f.status().await, Some(ExplanationStatus::Succeeded));
    assert_eq!(f.count("fit_explanations").await, 1);
}

#[tokio::test]
async fn a_failed_call_stores_nothing_and_leaves_one_record_without_content() {
    let scored_answer = json!({ "items": [], "score": 5 }).to_string();
    for step in [
        FakeStep::Fail(LlmError::AuthenticationFailed),
        FakeStep::Respond(scored_answer),
    ] {
        let f = fixture().await;
        f.scored().await;
        // Every attempt of the gateway ends the same way.
        let repeat = match &step {
            FakeStep::Respond(output) => Some(output.clone()),
            _ => None,
        };
        f.fake.script(step);
        for _ in 0..3 {
            f.fake.script(match &repeat {
                Some(output) => FakeStep::Respond(output.clone()),
                None => FakeStep::Fail(LlmError::AuthenticationFailed),
            });
        }
        f.explain().await;
        assert_eq!(f.explain_outcomes().await, (0, 1, 0));
        assert_eq!(f.count("fit_explanations").await, 0);
        assert_eq!(f.status().await, Some(ExplanationStatus::Failed));
        assert_eq!(
            f.count("audit_logs WHERE details::text ILIKE '%long walks%'")
                .await,
            0
        );
    }
}

#[tokio::test]
async fn a_withdrawal_during_the_call_stores_nothing() {
    let f = fixture().await;
    f.scored().await;
    f.explain_while(one_real_quote(), async {
        f.grant(ConsentAction::Withdrawn).await;
    })
    .await;
    assert_eq!(f.count("fit_explanations").await, 0);
    assert_eq!(f.explain_outcomes().await, (0, 0, 0));
    assert_eq!(f.events("ai.discarded_consent_changed").await, 1);
    assert_eq!(f.status().await, None);
}

#[tokio::test]
async fn a_job_edit_during_the_call_discards_the_answer_and_asks_again() {
    let f = fixture().await;
    f.scored().await;
    f.queue.take_explanations();
    f.explain_while(one_real_quote(), async {
        f.run(&format!(
            "UPDATE jobs SET title = 'Another title' WHERE id = '{}'",
            f.job
        ))
        .await;
    })
    .await;
    assert_eq!(f.count("fit_explanations").await, 0);
    assert_eq!(f.explain_outcomes().await, (0, 0, 1));
    assert_eq!(f.queue.take_explanations().len(), 1);
}

#[tokio::test]
async fn two_tasks_of_one_application_at_once_pay_and_store_once() {
    let f = fixture().await;
    f.scored().await;
    f.two_tasks_at_once(async {}).await;
    assert_eq!(f.explain_requests(), 1);
    assert_eq!(f.explain_outcomes().await, (1, 0, 0));
    assert_eq!(f.count("fit_explanations").await, 1);
}

/// A request by staff deletes the claims, also the one of a call that is in flight.
#[tokio::test]
async fn a_request_by_staff_during_the_call_does_not_pay_twice() {
    let f = fixture().await;
    f.scored().await;
    f.two_tasks_at_once(async {
        let mut tx = testing::tenant_tx(&f.pool, f.org).await;
        reset_claims(&mut tx, f.application).await.unwrap();
        tx.commit().await.unwrap();
    })
    .await;
    assert_eq!(f.explain_requests(), 1);
    assert_eq!(f.count("fit_explanations").await, 1);
}

/// The older run asks again for itself, never for the call another process has in flight.
#[tokio::test]
async fn a_superseded_run_does_not_release_the_claim_of_a_call_in_flight() {
    let f = fixture().await;
    f.scored().await;
    let older = f.hold_explanation();
    let newer = f.hold_explanation();
    let newer_started = Notify::new();
    let older_ended = Notify::new();
    tokio::join!(
        async {
            f.explain().await;
            older_ended.notify_one();
        },
        async {
            older.0.notified().await;
            f.run(&format!(
                "UPDATE jobs SET title = 'Another title' WHERE id = '{}'",
                f.job
            ))
            .await;
            newer_started.notify_one();
            f.explain().await;
        },
        async {
            newer_started.notified().await;
            newer.0.notified().await;
            older.1.notify_one();
            older_ended.notified().await;
            // The task the older run asked for.
            f.explain().await;
            newer.1.notify_one();
        }
    );
    assert_eq!(f.explain_requests(), 2);
    assert_eq!(f.count("fit_explanations").await, 1);
}

#[tokio::test]
async fn an_older_parse_never_replaces_or_deletes_the_newer_explanation() {
    let f = fixture().await;
    let (grant, document, _) = f.scored().await;
    f.queue.take_explanations();
    let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    f.fake.script(FakeStep::Gated {
        output: one_real_quote(),
        started: started.clone(),
        release: release.clone(),
    });
    tokio::join!(f.explain(), async {
        started.notified().await;
        let newer = f.parse(document, grant, &["Rust"]).await;
        f.text(newer, RESUME).await;
        f.evaluate().await;
        f.fake.script(FakeStep::Respond(one_real_quote()));
        f.explain().await;
        release.notify_one();
    });
    assert_eq!(f.explain_outcomes().await, (1, 0, 1));
    assert_eq!(f.status().await, Some(ExplanationStatus::Succeeded));
    assert_eq!(f.count("fit_explanations").await, 1);
}

#[tokio::test]
async fn a_retried_finalization_leaves_one_record_of_the_explanation() {
    for branch in ["stored", "failed", "superseded", "consent changed"] {
        let mut f = fixture().await;
        f.jobs.lock_timeout = Duration::from_millis(500);
        f.scored().await;
        let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        // Every branch is held in its call: the preparation locks the application too, and must
        // be over when the lock is taken.
        let invalid = json!({ "items": [], "score": 5 }).to_string();
        f.fake.script(FakeStep::Gated {
            output: if branch == "failed" {
                invalid.clone()
            } else {
                one_real_quote()
            },
            started: started.clone(),
            release: release.clone(),
        });
        if branch == "failed" {
            for _ in 0..3 {
                f.fake.script(FakeStep::Respond(invalid.clone()));
            }
        }
        let meanwhile = async {
            started.notified().await;
            if branch == "superseded" {
                f.run(&format!(
                    "UPDATE jobs SET title = 'Another title' WHERE id = '{}'",
                    f.job
                ))
                .await;
            } else if branch == "consent changed" {
                f.grant(ConsentAction::Withdrawn).await;
            }
        };
        f.against_a_lock(
            &locked_application(&f),
            meanwhile,
            Some(release.clone()),
            f.explain(),
        )
        .await;
        let expected = match branch {
            "stored" => (1, 0, 0),
            "failed" => (0, 1, 0),
            "superseded" => (0, 0, 1),
            _ => (0, 0, 0),
        };
        assert_eq!(f.explain_outcomes().await, expected, "{branch}");
        let consent = i64::from(branch == "consent changed");
        assert_eq!(
            f.events("ai.discarded_consent_changed").await,
            consent,
            "{branch}"
        );
    }
}

#[tokio::test]
async fn a_job_edit_that_commits_during_the_finalization_discards_the_answer() {
    let f = fixture().await;
    f.scored().await;
    f.queue.take_explanations();
    let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    f.fake.script(FakeStep::Gated {
        output: one_real_quote(),
        started: started.clone(),
        release: release.clone(),
    });
    let finished = AtomicBool::new(false);
    let run = async {
        f.explain().await;
        finished.store(true, Ordering::SeqCst);
    };
    tokio::join!(run, async {
        started.notified().await;
        let mut edit = f.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *edit)
            .await
            .unwrap();
        sqlx::query("UPDATE jobs SET description = 'A new description' WHERE id = $1")
            .bind(f.job)
            .execute(&mut *edit)
            .await
            .unwrap();
        release.notify_one();
        // Commit once the database reports that the finalization waits for the job. A run that
        // ends without waiting fails the assertions below.
        while !finished.load(Ordering::SeqCst) {
            let waiting: i64 = f
                .sql(
                    "SELECT count(*) FROM pg_stat_activity
                     WHERE datname = current_database() AND wait_event_type = 'Lock'",
                )
                .await;
            if waiting > 0 {
                break;
            }
            tokio::task::yield_now().await;
        }
        edit.commit().await.unwrap();
    });
    assert_eq!(f.explain_outcomes().await, (0, 0, 1));
    assert_eq!(f.count("fit_explanations").await, 0);
    assert_eq!(f.queue.take_explanations().len(), 1);
}

#[tokio::test]
async fn no_second_request_is_sent_once_the_inputs_changed() {
    let f = fixture().await;
    f.scored().await;
    // An answer outside the schema, which the gateway would otherwise ask for again.
    let outside_the_schema = json!({ "items": [], "score": 5 }).to_string();
    f.explain_while(outside_the_schema, async {
        f.run(&format!(
            "UPDATE jobs SET title = 'Another title' WHERE id = '{}'",
            f.job
        ))
        .await;
    })
    .await;
    assert_eq!(f.explain_requests(), 1);
    assert_eq!(f.explain_outcomes().await, (0, 0, 1));
    let listed: i32 = f
        .sql(
            "SELECT jsonb_array_length(details -> 'usage_record_ids') FROM audit_logs
             WHERE action = 'ai.discarded_superseded'",
        )
        .await;
    assert_eq!(listed, 1);
}

#[tokio::test]
async fn changed_criteria_are_explained_again_only_after_the_approval() {
    let f = fixture().await;
    let (grant, document, _) = f.scored().await;
    f.fake.script(FakeStep::Respond(one_real_quote()));
    f.explain().await;
    let input_hash = "SELECT input_hash FROM fit_explanations";
    let before: Vec<u8> = f.sql(input_hash).await;

    f.run(&format!(
        "UPDATE jobs SET status = 'draft' WHERE id = '{}'",
        f.job
    ))
    .await;
    f.criteria(&[("Go", 100)]).await;
    let parsed = f.parse(document, grant, &["Go"]).await;
    f.text(parsed, RESUME).await;
    let input = ReevaluateFitInput {
        organization_id: f.org.as_uuid(),
        business_unit_id: f.unit.as_uuid(),
        job_id: f.job,
    };
    f.jobs.reevaluate(input).await.expect("the job");
    f.drain().await;
    f.explain().await;
    assert_eq!(f.explain_requests(), 1);
    assert!(
        f.read_explanation()
            .await
            .is_none_or(|found| found.items.is_empty())
    );

    f.open_job().await;
    f.jobs.reevaluate(input).await.expect("the job");
    f.drain().await;
    let found = f.read_explanation().await.expect("pending");
    assert_eq!(found.status, ExplanationStatus::Pending);
    assert!(found.items.is_empty());
    f.fake.script(FakeStep::Respond(one_real_quote()));
    f.explain().await;
    assert_eq!(f.status().await, Some(ExplanationStatus::Succeeded));
    let after: Vec<u8> = f.sql(input_hash).await;
    assert_ne!(before, after);
}

#[tokio::test]
async fn an_audit_read_names_the_explained_criteria_until_the_payload_is_erased() {
    let f = fixture().await;
    f.scored().await;
    f.fake.script(FakeStep::Respond(one_real_quote()));
    f.explain().await;
    let names = async || -> Vec<String> {
        let mut tx = testing::tenant_tx(&f.pool, f.org).await;
        let entries = ai_audit::list(&mut tx, AiAuditFilter::default(), None, 10)
            .await
            .expect("list");
        let explained = entries.iter().find(|e| e.feature == "fit.explain").unwrap();
        let criteria = &explained.weights.criteria;
        criteria.iter().map(|c| c.name.clone()).collect()
    };
    assert_eq!(names().await, ["Rust", CANARY]);
    f.run("DELETE FROM ai_audit_payloads").await;
    assert_eq!(
        names().await,
        [1_u128, 2].map(|id| Uuid::from_u128(id).to_string())
    );
}

#[tokio::test]
async fn before_the_late_purge_a_new_grant_reads_and_sends_nothing_of_the_old_one() {
    let f = fixture().await;
    let (_, _, parse) = f.scored().await;
    // The text of an OCR parse is AI output of its grant.
    f.run(&format!(
        "UPDATE resume_parses SET extractor = 'vision_ocr' WHERE id = '{parse}'"
    ))
    .await;
    f.fake.script(FakeStep::Respond(one_real_quote()));
    f.explain().await;
    assert_eq!(f.explain_requests(), 1);
    f.grant(ConsentAction::Withdrawn).await;
    f.grant(ConsentAction::Granted).await;

    assert!(f.read_explanation().await.is_none());
    f.explain().await;
    assert_eq!(f.explain_requests(), 1);
}

/// The fit detail reads the scores and the explanation in separate `READ COMMITTED` statements. A
/// resume that was explained before can be published again between them: here a resume held for
/// review is accepted.
#[tokio::test]
async fn a_parse_published_between_the_two_reads_shows_no_explanation_beside_the_older_one() {
    let f = fixture().await;
    f.criteria(&[("Rust", 100)]).await;
    let (grant, _, scored_parse) = f.ready(&["Rust"]).await;
    let newer = f.document(f.application, None).await;
    let parse = f.parse(newer, grant, &["Rust"]).await;
    f.text(parse, RESUME).await;
    f.evaluate().await;
    f.fake.script(FakeStep::Respond(one_real_quote()));
    f.explain().await;
    let review = |status: &str| {
        format!("UPDATE candidate_documents SET review_status = '{status}' WHERE id = '{newer}'")
    };
    f.run(&review("pending_review")).await;
    f.evaluate().await;

    let mut tx = testing::tenant_tx(&f.pool, f.org).await;
    let support = f
        .jobs
        .gateway
        .embedding_support(&mut tx, false)
        .await
        .unwrap();
    let (standing, scored) = read::detail(
        &mut tx,
        &f.jobs.keys,
        &support,
        f.unit,
        f.candidate,
        f.application,
        f.now,
    )
    .await
    .unwrap()
    .expect("the application");
    let scored = scored.expect("scored");
    assert_eq!(scored.resume_parse_id, scored_parse);

    f.run(&review("accepted")).await;

    let found = explanation(
        &mut tx,
        &f.jobs.keys,
        &support,
        f.unit,
        f.application,
        standing,
        Some(&scored),
        f.now,
    )
    .await
    .unwrap()
    .expect("an explanation");
    assert_eq!(found.status, ExplanationStatus::Pending);
    assert!(found.items.is_empty());
    assert!(found.generated_at.is_none() && found.provider.is_none() && found.model.is_none());
}

type Gate = (Arc<Notify>, Arc<Notify>);

/// A configuration the test can change, and holds on the next reads of it that take no lock.
#[derive(Clone)]
struct Switchable {
    model: Arc<Mutex<&'static str>>,
    holds: Arc<Mutex<VecDeque<Gate>>>,
}

impl Switchable {
    fn current(&self) -> StaticCredentialResolver {
        StaticCredentialResolver::new(config(Some(*self.model.lock().unwrap())))
    }

    fn switch(&self) {
        *self.model.lock().unwrap() = "other-embed";
    }
}

impl CredentialResolver for Switchable {
    fn resolve(
        &self,
        organization_id: Uuid,
    ) -> BoxFuture<'_, Result<Option<ProviderConfig>, LlmError>> {
        let current = self.current();
        Box::pin(async move { current.resolve(organization_id).await })
    }

    fn embedding_support<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        lock: bool,
    ) -> BoxFuture<'a, Result<EmbeddingSupport, LlmError>> {
        let hold = if lock {
            None
        } else {
            self.holds.lock().unwrap().pop_front()
        };
        Box::pin(async move {
            if let Some((reached, release)) = hold {
                reached.notify_one();
                release.notified().await;
            }
            self.current().embedding_support(tx, lock).await
        })
    }
}

impl Fixture {
    fn switchable(&mut self) -> Switchable {
        let resolver = Switchable {
            model: Arc::new(Mutex::new("fake-embed")),
            holds: Arc::default(),
        };
        self.jobs.gateway = gateway(
            &self.pool,
            self.fake.clone(),
            Arc::new(ManualClock::new(self.now).holding(Duration::from_secs(60))),
            resolver.clone(),
        );
        resolver
    }
}

#[tokio::test]
async fn a_changed_configuration_hides_the_explanation_and_asks_for_a_new_one() {
    let mut f = fixture().await;
    let configuration = f.switchable();
    f.scored().await;
    f.fake.script(FakeStep::Respond(one_real_quote()));
    f.explain().await;
    let input_hash = "SELECT input_hash FROM fit_explanations";
    let before: Vec<u8> = f.sql(input_hash).await;

    configuration.switch();
    assert!(f.read_explanation().await.is_none());
    f.evaluate().await;
    assert_eq!(f.status().await, Some(ExplanationStatus::Pending));
    f.fake.script(FakeStep::Respond(one_real_quote()));
    f.explain().await;
    assert_eq!(f.status().await, Some(ExplanationStatus::Succeeded));
    let after: Vec<u8> = f.sql(input_hash).await;
    assert_ne!(before, after);
}

#[tokio::test]
async fn an_evaluation_of_another_configuration_is_not_explained() {
    let mut f = fixture().await;
    let configuration = f.switchable();
    f.scored().await;
    configuration.switch();
    f.explain().await;
    assert_eq!(f.explain_requests(), 0);
    assert_eq!(f.count("fit_explanations").await, 0);
}

#[tokio::test]
async fn a_switch_during_the_call_discards_the_answer() {
    let mut f = fixture().await;
    let configuration = f.switchable();
    f.scored().await;
    f.explain_while(one_real_quote(), async { configuration.switch() })
        .await;
    assert_eq!(f.count("fit_explanations").await, 0);
    assert_eq!(f.explain_outcomes().await, (0, 0, 1));
}

#[tokio::test]
async fn criteria_saved_while_the_call_is_prepared_wait_for_it() {
    let mut f = fixture().await;
    let configuration = f.switchable();
    f.scored().await;
    // The read of the call's preparation, then the check before the request.
    let gate = || (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let ((reached, resume), (checking, send)) = (gate(), gate());
    configuration.holds.lock().unwrap().extend([
        (reached.clone(), resume.clone()),
        (checking.clone(), send.clone()),
    ]);
    let saved = AtomicBool::new(false);
    let meanwhile = async {
        // The criteria are read, the hash is not.
        reached.notified().await;
        let save = async {
            f.criteria(&[("Golang", 100)]).await;
            saved.store(true, Ordering::SeqCst);
        };
        let watch = async {
            let waited = loop {
                if saved.load(Ordering::SeqCst) {
                    break false;
                }
                let waiting: i64 = f
                    .sql(
                        "SELECT count(*) FROM pg_stat_activity
                         WHERE datname = current_database() AND wait_event_type = 'Lock'",
                    )
                    .await;
                if waiting > 0 {
                    break true;
                }
                tokio::task::yield_now().await;
            };
            resume.notify_one();
            waited
        };
        let ((), waited) = tokio::join!(save, watch);
        checking.notified().await;
        send.notify_one();
        waited
    };
    let ((), waited) = tokio::join!(f.explain(), meanwhile);
    assert!(waited, "the save did not wait for the job lock");
    // The hash of the call was of the criteria it was made from, so the check refuses it.
    assert_eq!(f.explain_requests(), 0);
    assert_eq!(f.count("fit_explanations").await, 0);
}

#[tokio::test]
async fn a_job_that_closes_before_the_request_is_not_explained() {
    let mut f = fixture().await;
    let configuration = f.switchable();
    f.scored().await;
    let (checking, send) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let ready = Arc::new(Notify::new());
    ready.notify_one();
    // The read of the call's preparation passes, and the check before the request waits.
    configuration.holds.lock().unwrap().extend([
        (Arc::new(Notify::new()), ready),
        (checking.clone(), send.clone()),
    ]);
    tokio::join!(f.explain(), async {
        checking.notified().await;
        f.run(&format!(
            "UPDATE jobs SET status = 'closed', closed_at = now() WHERE id = '{}'",
            f.job
        ))
        .await;
        send.notify_one();
    });
    assert_eq!(f.explain_requests(), 0);
    assert_eq!(f.count("fit_explanations").await, 0);
}

#[tokio::test]
async fn an_explanation_that_times_out_at_the_job_gate_commits_on_a_retry_of_one_call() {
    let mut f = fixture().await;
    f.jobs.lock_timeout = Duration::from_millis(500);
    f.scored().await;
    let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    f.fake.script(FakeStep::Gated {
        output: one_real_quote(),
        started: started.clone(),
        release: release.clone(),
    });
    let gate = writer_at_the_gate(f.job);

    f.against_a_lock(
        &gate,
        started.notified(),
        Some(release.clone()),
        f.explain(),
    )
    .await;

    assert_eq!(f.explain_requests(), 1);
    assert_eq!(f.status().await, Some(ExplanationStatus::Succeeded));
}
