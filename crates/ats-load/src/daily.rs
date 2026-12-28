//! The product's daily maintenance jobs, which a volume run holds: one that starts while a
//! scenario is measured would be measured with it (spec `docs/specs/pipeline-and-scorecards.md`
//! §7.9).

use sqlx::PgPool;

/// A job that the product schedules once a day.
pub struct DailyJob {
    /// The job's name, which is its queue in `underway.task`.
    pub queue: &'static str,
    /// Its default schedule, and the file under `crates/` that declares it.
    pub schedule: &'static str,
    pub declared_in: &'static str,
}

/// Every daily job. `tests/daily_jobs.rs` fails when the product has a schedule that is not here.
pub const HELD: [DailyJob; 4] = [
    DailyJob {
        queue: "privacy.retention_sweep",
        schedule: "0 3 * * *",
        declared_in: "ats-core/src/privacy/jobs.rs",
    },
    DailyJob {
        queue: "talent.maintenance_sweep",
        schedule: "0 30 3 * * *[UTC]",
        declared_in: "ats-workers/src/talent_jobs.rs",
    },
    DailyJob {
        queue: "webhooks.retention",
        schedule: "0 30 3 * * *[UTC]",
        declared_in: "ats-workers/src/webhooks.rs",
    },
    DailyJob {
        queue: "resumes.recover",
        schedule: "0 0 4 * * *[UTC]",
        declared_in: "ats-workers/src/resume_jobs.rs",
    },
];

/// Makes every task of a daily job enqueued from here on wait a day, inside the throwaway
/// database, so no worker starts it. Every other task runs as it does without this.
pub async fn hold(pool: &PgPool) -> Result<(), String> {
    let queues = HELD.map(|job| format!("'{}'", job.queue)).join(", ");
    // The names are the constants above, never input.
    let trigger = format!(
        "CREATE TRIGGER ats_load_hold_daily BEFORE INSERT ON underway.task
         FOR EACH ROW WHEN (NEW.task_queue_name IN ({queues}))
         EXECUTE FUNCTION public.ats_load_hold_daily()"
    );
    for statement in [
        "CREATE FUNCTION public.ats_load_hold_daily() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN NEW.delay := interval '1 day'; RETURN NEW; END $$",
        trigger.as_str(),
    ] {
        sqlx::query(statement)
            .execute(pool)
            .await
            .map_err(|error| format!("cannot hold the daily jobs: {error}"))?;
    }
    Ok(())
}
