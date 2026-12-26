//! The open boards learn of the first score of a card, and of no later one (pipeline spec 7.10).

use ats_core::ai::EmbedStep;

use super::{Fixture, fixture};

impl Fixture {
    /// The recorded events that name this application and nothing else.
    async fn card_events(&self) -> i64 {
        self.count(&format!(
            "pipeline_events WHERE kind = 'candidates_changed' AND job_id = '{}'
                 AND application_ids = ARRAY['{}'::uuid] AND stage_ids = '{{}}'",
            self.job, self.application
        ))
        .await
    }

    async fn all_events(&self) -> i64 {
        self.count("pipeline_events").await
    }
}

#[tokio::test]
async fn only_the_first_evaluation_reaches_the_board() {
    let f = fixture().await;
    f.ready(&["Rust"]).await;
    let before = f.all_events().await;

    f.evaluate().await;
    assert_eq!(f.card_events().await, 1);
    assert_eq!(f.all_events().await, before + 1);

    // A current evaluation, a later one, and a re-score.
    f.evaluate().await;
    f.criteria(&[("Rust", 50), ("Go", 50)]).await;
    f.evaluate().await;
    f.run(&format!(
        "UPDATE jobs SET match_settings_version = 2 WHERE id = '{}'",
        f.job
    ))
    .await;
    f.jobs
        .rescore(f.input(f.application))
        .await
        .expect("the re-score");
    let revision: i64 = f
        .sql("SELECT revision FROM application_fit_evaluations")
        .await;
    assert_eq!(revision, 3);
    assert_eq!(f.all_events().await, before + 1);
}

#[tokio::test]
async fn a_refused_evaluation_records_no_event() {
    let f = fixture().await;
    f.ready(&["Rust"]).await;
    let before = f.all_events().await;
    f.evaluate_while(async {
        f.run(&format!(
            "UPDATE jobs SET match_settings_version = 2 WHERE id = '{}'",
            f.job
        ))
        .await;
    })
    .await;
    assert_eq!(f.scores().await, 0);
    assert_eq!(f.all_events().await, before);
}

#[tokio::test]
async fn an_evaluation_that_rolls_back_records_no_event() {
    let f = fixture().await;
    f.ready(&["Rust"]).await;
    let before = f.all_events().await;
    // Fails at the commit, after everything the transaction wrote.
    sqlx::raw_sql(
        "CREATE FUNCTION refuse_commit() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN RAISE EXCEPTION 'refused'; END $$;
         CREATE CONSTRAINT TRIGGER refuse_commit AFTER INSERT ON application_fit_evaluations
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION refuse_commit();",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    f.fake.script_embed(EmbedStep::Answer);

    // How the run ends is not at stake here: nothing of its transaction may stay.
    let _ = f.jobs.evaluate(f.input(f.application)).await;
    assert_eq!(f.scores().await, 0);
    assert_eq!(f.all_events().await, before);
}
