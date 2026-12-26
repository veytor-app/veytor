//! A score refused before anything was sent (resume matching spec §7.6).

use ats_core::calibration::configuration::rescore_organization;
use ats_core::queue::{EvaluateFitInput, RescoreOrganizationInput};

use super::*;

impl Fixture {
    fn limits(&mut self, rate_per_minute: u32, monthly_token_budget: u64) {
        let settings = GatewaySettings {
            rate_per_minute,
            monthly_token_budget,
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

    /// Runs the job with the budget used up: it ends, stores nothing and records no failure,
    /// and the hourly sweep asks again.
    async fn refused_by_the_budget(&mut self) {
        self.limits(u32::MAX, 1);
        let (scores, requests) = (self.scores().await, self.fake.embed_requests().len());
        self.evaluate().await;
        assert_eq!(self.scores().await, scores);
        assert_eq!(self.fake.embed_requests().len(), requests);
        assert_eq!(self.events("ai.failed_after_call").await, 0);
        assert!(self.queue.take_evaluations().is_empty());

        let input = RescoreOrganizationInput {
            organization_id: self.org.as_uuid(),
            target: None,
        };
        rescore_organization(&self.jobs, input)
            .await
            .expect("the sweep");
        let swept = EvaluateFitInput {
            in_bulk: true,
            ..self.input(self.application)
        };
        assert_eq!(self.queue.take_evaluations(), [swept]);
    }
}

#[tokio::test]
async fn a_used_up_budget_ends_the_task_before_the_criteria_are_embedded() {
    let mut f = fixture().await;
    f.ready(&["Rust"]).await;
    f.refused_by_the_budget().await;
}

#[tokio::test]
async fn a_used_up_budget_ends_the_task_before_the_skills_are_embedded() {
    let mut f = fixture().await;
    let (grant, document, _) = f.ready(&["Rust"]).await;
    f.evaluate().await;
    // A new skill needs a candidate request; the criterion vectors are stored.
    f.parse(document, grant, &["Rust", "Go"]).await;
    f.refused_by_the_budget().await;
}

#[tokio::test]
async fn a_rate_limit_still_retries_the_task() {
    let mut f = fixture().await;
    f.ready(&["Rust"]).await;
    f.limits(0, u64::MAX / 4);
    assert!(f.jobs.evaluate(f.input(f.application)).await.is_err());
    assert!(f.fake.embed_requests().is_empty());
}
