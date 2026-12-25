//! An explanation that was refused before anything was sent is asked for again by the hourly
//! sweep (resume matching spec §7.7).

use ats_core::calibration::configuration::rescore_organization;
use ats_core::queue::{EXPLAIN_FIT_QUEUE, RescoreOrganizationInput};

use super::*;

impl Fixture {
    fn explanation_input(&self, application: Uuid) -> ExplainFitInput {
        ExplainFitInput {
            organization_id: self.org.as_uuid(),
            business_unit_id: self.unit.as_uuid(),
            application_id: application,
        }
    }

    /// The explanations one run of the hourly sweep asks for.
    async fn swept(&self) -> Vec<ExplainFitInput> {
        let input = RescoreOrganizationInput {
            organization_id: self.org.as_uuid(),
            target: None,
        };
        rescore_organization(&self.jobs, input)
            .await
            .expect("the sweep");
        self.queue.take_explanations()
    }

    /// A gateway with these limits.
    fn limited(&mut self, monthly_token_budget: u64, max_input_tokens: u64) {
        let settings = GatewaySettings {
            rate_per_minute: u32::MAX,
            monthly_token_budget,
            max_input_tokens,
            ..GatewaySettings::default()
        };
        self.jobs.gateway = LlmGateway::new(
            settings,
            Arc::new(StaticCredentialResolver::new(config(Some("fake-embed")))),
            Arc::new(InMemoryUsageStore::new()),
            Arc::new(ManualClock::new(self.now).holding(Duration::from_secs(60))),
        )
        .with_provider(self.fake.clone())
        .with_authorization_pool(self.pool.clone());
    }

    /// A queued explanation task of each of these applications, in `state`.
    async fn tasks(&self, applications: &[Uuid], state: &str) {
        self.run(&format!(
            "INSERT INTO underway.task_queue (name) VALUES ('{EXPLAIN_FIT_QUEUE}')
             ON CONFLICT (name) DO NOTHING"
        ))
        .await;
        let ids: Vec<String> = applications.iter().map(Uuid::to_string).collect();
        self.run(&format!(
            "INSERT INTO underway.task (id, task_queue_name, input, state)
             SELECT gen_random_uuid(), '{EXPLAIN_FIT_QUEUE}', jsonb_build_object('step_input',
                        jsonb_build_object('organization_id', '{}'::uuid, 'application_id', id)),
                    '{state}'
             FROM unnest('{{{}}}'::uuid[]) AS id",
            self.org.as_uuid(),
            ids.join(",")
        ))
        .await;
    }

    /// A scored application whose first request for an explanation was taken off the queue.
    async fn unexplained() -> Self {
        let f = fixture().await;
        f.scored().await;
        f.queue.take_explanations();
        f
    }
}

#[tokio::test]
async fn a_used_up_budget_ends_the_run_and_the_sweep_asks_in_the_next_window() {
    let mut f = Fixture::unexplained().await;
    f.limited(1, 100_000);
    // The job ends without a retry.
    f.explain().await;
    assert_eq!(f.explain_requests(), 0);
    assert!(f.queue.take_explanations().is_empty());
    assert_eq!(f.status().await, Some(ExplanationStatus::Pending));

    f.limited(u64::MAX / 4, 100_000);
    assert_eq!(f.swept().await, [f.explanation_input(f.application)]);
    f.fake.script(FakeStep::Respond(one_real_quote()));
    f.explain().await;
    assert_eq!(f.status().await, Some(ExplanationStatus::Succeeded));
    assert!(f.swept().await.is_empty());
}

#[tokio::test]
async fn a_dead_task_is_asked_for_again_and_an_unfinished_one_is_not() {
    let f = Fixture::unexplained().await;
    f.tasks(&[f.application], "failed").await;
    assert_eq!(f.swept().await.len(), 1);
    for state in ["pending", "in_progress"] {
        f.run("DELETE FROM underway.task").await;
        f.tasks(&[f.application], state).await;
        assert!(f.swept().await.is_empty(), "{state}");
    }
}

#[tokio::test]
async fn a_call_that_failed_after_dispatch_is_never_asked_for_again() {
    let f = Fixture::unexplained().await;
    f.fake
        .script(FakeStep::Fail(LlmError::ProviderRejected { status: 400 }));
    f.explain().await;
    assert_eq!(f.status().await, Some(ExplanationStatus::Failed));
    assert!(f.swept().await.is_empty());
}

#[tokio::test]
async fn an_input_over_the_limit_reads_failed_and_is_left_alone() {
    let mut f = Fixture::unexplained().await;
    f.limited(u64::MAX / 4, 1);
    f.explain().await;
    assert_eq!(f.explain_requests(), 0);
    assert_eq!(f.status().await, Some(ExplanationStatus::Failed));
    assert!(f.swept().await.is_empty());
}

#[tokio::test]
async fn with_no_provider_the_read_has_no_explanation() {
    let mut f = Fixture::unexplained().await;
    f.jobs.gateway = gateway(
        &f.pool,
        f.fake.clone(),
        Arc::new(ManualClock::new(f.now)),
        StaticCredentialResolver::none(),
    );
    f.explain().await;
    assert!(f.read_explanation().await.is_none());
    assert!(f.swept().await.is_empty());
    assert_eq!(f.explain_requests(), 0);
}

#[tokio::test]
async fn a_job_that_is_not_open_is_not_explained() {
    let f = Fixture::unexplained().await;
    for status in ["draft", "closed"] {
        f.run(&format!(
            "UPDATE jobs SET status = '{status}', closed_at = CASE WHEN '{status}' = 'closed' THEN now() END
             WHERE id = '{}'",
            f.job
        ))
        .await;
        f.explain().await;
        assert!(f.swept().await.is_empty(), "{status}");
    }
    assert_eq!(f.explain_requests(), 0);
    f.run(&format!(
        "UPDATE jobs SET closed_at = NULL, status = 'open', opened_at = now() WHERE id = '{}'",
        f.job
    ))
    .await;
    assert_eq!(f.swept().await.len(), 1);
}

#[tokio::test]
async fn the_sweep_asks_nothing_after_a_withdrawal_or_under_another_grant() {
    let f = Fixture::unexplained().await;
    f.grant(ConsentAction::Withdrawn).await;
    assert!(f.swept().await.is_empty());
    f.grant(ConsentAction::Granted).await;
    assert!(f.swept().await.is_empty());
}

#[tokio::test]
async fn one_run_of_the_sweep_asks_for_at_most_500_and_the_next_for_the_rest() {
    let f = fixture().await;
    let (grant, ..) = f.scored().await;
    let mut applications = vec![f.application];
    for _ in 0..501 {
        let application = insert_application(&f.pool, f.org, f.unit, f.candidate, f.owner, f.now)
            .await
            .application_id;
        applications.push(application);
    }
    f.run(
        "UPDATE jobs j SET status = 'open', opened_at = now(), requirements_json =
             (SELECT requirements_json FROM jobs WHERE status = 'open' LIMIT 1)",
    )
    .await;
    for application in &applications[1..] {
        let document = f.document(*application, None).await;
        let parse = f.parse(document, grant, &["Rust"]).await;
        f.text(parse, RESUME).await;
        f.jobs
            .evaluate(f.input(*application))
            .await
            .expect("the job");
    }
    f.queue.take_explanations();

    let first: Vec<Uuid> = f.swept().await.iter().map(|i| i.application_id).collect();
    assert_eq!(first.len(), 500);
    f.tasks(&first, "pending").await;
    let rest: Vec<Uuid> = f.swept().await.iter().map(|i| i.application_id).collect();
    assert_eq!(rest.len(), 2);
    assert!(rest.iter().all(|id| !first.contains(id)));
}
