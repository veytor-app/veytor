//! The match ranking scenario (resume matching spec §6.8): the ranked list, its preview and the
//! save of the match settings on two jobs of 120,000 applications.
//!
//! The scenario and its choices are in `scenarios/match-ranking/README.md`.

use std::time::Duration;

use ats_core::ai::{CredentialResolver, EnvCredentialResolver, ProviderKind};
use ats_core::auth::api_keys;
use ats_core::candidates::identity::{DigestKeys, ProofKind};
use ats_core::fit::ranking;
use ats_core::fit::score::criteria_digest;
use ats_core::ids::{BusinessUnitId, JobId, OrganizationId};
use ats_core::jobs::Criterion;
use ats_core::talent::embedding_config_digest;
use ats_core::tenancy::TenantTx;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sqlx::{PgConnection, PgPool};
use tokio::time::Instant;
use uuid::Uuid;

use crate::paced;
use crate::report::{OperationSpec, SettleOutcome, SettleRate, Tally};

pub const NAME: &str = "match-ranking";
pub const SEED_SQL: &str = include_str!("../../scenarios/match-ranking/seed.sql");
pub const BUDGETS_JSON: &str = include_str!("../../scenarios/match-ranking/budgets.json");
pub const DEFAULT_OPERATIONS: u64 = 4_000;
/// The rows the seed numbers, over both jobs.
const ROWS: i32 = 240_000;

/// The provider the API is started with.
pub const API_ENV: [(&str, &str); 4] = [
    ("LLM_PROVIDER", "fake"),
    ("LLM_MODEL", "fake-model"),
    ("LLM_EMBEDDING_MODEL", "fake-embed"),
    ("LLM_CREDENTIALS_FALLBACK", "env"),
];

const RANKING: &str = "/v1/business-units/{business_unit_id}/jobs/{job_id}/ranking";
const SETTINGS: &str = "/v1/business-units/{business_unit_id}/jobs/{job_id}/match-settings";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// A cursor for every this many scored rows, and every this many applications.
const CURSOR_EVERY: i64 = 2_000;

/// The requests of a pass with one session.
pub const ONE_SESSION_REQUESTS: u64 = 50;

/// Changes the name of the criterion of both jobs, or changes it back: every stored score is
/// stale while the name differs, as right after a criteria edit.
pub async fn rename_criterion(
    pool: &PgPool,
    scope_job: &Dataset,
    name: &str,
) -> Result<(), String> {
    let mut connection = pool.acquire().await.map_err(|error| error.to_string())?;
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', false)")
        .execute(&mut *connection)
        .await
        .map_err(|error| error.to_string())?;
    let changed = sqlx::query(
        "UPDATE jobs SET requirements_json =
             jsonb_set(requirements_json, '{criteria,0,name}', to_jsonb($2::text))
         WHERE id = ANY($1)",
    )
    .bind(vec![scope_job.job, scope_job.scored_job])
    .bind(name)
    .execute(&mut *connection)
    .await
    .map_err(|error| error.to_string())?
    .rows_affected();
    sqlx::query("SELECT set_config('talvoro.system_access', 'off', false)")
        .execute(&mut *connection)
        .await
        .map_err(|error| error.to_string())?;
    if changed != 2 {
        return Err(format!("the criteria edit changed {changed} jobs, not 2"));
    }
    Ok(())
}

/// Drops the background tasks that the saves of a phase left, so the next pass does not run them.
pub async fn drop_tasks(pool: &PgPool) -> Result<(), String> {
    sqlx::query("DELETE FROM underway.task WHERE state IN ('pending', 'in_progress')")
        .execute(pool)
        .await
        .map_err(|error| format!("cannot drop the background tasks: {error}"))?;
    Ok(())
}

/// Makes every task enqueued from here on wait a day, inside the throwaway database, so the
/// code of a request stays as it is and no worker takes its task.
pub async fn hold_tasks(pool: &PgPool) -> Result<(), String> {
    for statement in [
        "CREATE FUNCTION public.ats_load_hold() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN NEW.delay := interval '1 day'; RETURN NEW; END $$",
        "CREATE TRIGGER ats_load_hold BEFORE INSERT ON underway.task
         FOR EACH ROW EXECUTE FUNCTION public.ats_load_hold()",
    ] {
        sqlx::query(statement)
            .execute(pool)
            .await
            .map_err(|error| format!("cannot hold the background tasks: {error}"))?;
    }
    Ok(())
}

/// Ends [`hold_tasks`].
pub async fn release_tasks(pool: &PgPool) -> Result<(), String> {
    sqlx::query("DROP FUNCTION public.ats_load_hold() CASCADE")
        .execute(pool)
        .await
        .map_err(|error| format!("cannot release the background tasks: {error}"))?;
    Ok(())
}

/// In the order they run.
pub const OPERATIONS: [OperationSpec; 8] = [
    OperationSpec {
        name: "ranking_first_page",
        method: "GET",
        route: RANKING,
    },
    OperationSpec {
        name: "ranking_next_page",
        method: "GET",
        route: RANKING,
    },
    OperationSpec {
        name: "ranking_preview",
        method: "GET",
        route: RANKING,
    },
    OperationSpec {
        name: "ranking_not_scored_page",
        method: "GET",
        route: RANKING,
    },
    OperationSpec {
        name: "ranking_scored_first_page",
        method: "GET",
        route: RANKING,
    },
    OperationSpec {
        name: "ranking_scored_next_page",
        method: "GET",
        route: RANKING,
    },
    OperationSpec {
        name: "ranking_scored_preview",
        method: "GET",
        route: RANKING,
    },
    OperationSpec {
        name: "match_settings_save",
        method: "PUT",
        route: SETTINGS,
    },
];

/// Saves weights that no session of [`drive`] sends, so the settings take a new version and the
/// save starts a fan-out of its own. [`drop_tasks`] deleted the ones of the saves before it.
pub async fn fresh_save(dataset: &Dataset, base_url: &str, key: &str) -> Result<(), String> {
    let (path, _) = dataset.request("match_settings_save", 0);
    let response = reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|error| format!("cannot build the HTTP client: {error}"))?
        .put(format!("{base_url}{path}"))
        .header("content-type", "application/json")
        .body(r#"{"weights":{"overall_skill":50,"recent_skill":50,"seniority":0},"recency_window_months":36,"seniority_level":null}"#)
        .bearer_auth(key)
        .send()
        .await
        .map_err(|error| format!("the last save: {error}"))?;
    match response.status() {
        status if status.is_success() => Ok(()),
        status => Err(format!("the last save: status {status}")),
    }
}

/// The time the fan-out of the last save may take before the run fails.
const FAN_OUT_LIMIT: Duration = Duration::from_secs(600);

/// Waits until the workers of a running API paged the whole job for its current settings: the
/// 240 batches of §6.8. The answer is the time waited.
pub async fn fan_out_finished(
    connection: &mut PgConnection,
    job: Uuid,
) -> Result<Duration, String> {
    until_done(async || {
        sqlx::query_scalar(
            "SELECT coalesce(bool_or(r.completed_at IS NOT NULL), false)
             FROM job_rescore_runs r JOIN jobs j ON j.organization_id = r.organization_id
               AND j.id = r.job_id AND j.match_settings_version = r.match_settings_version
             WHERE j.id = $1",
        )
        .bind(job)
        .fetch_one(&mut *connection)
        .await
        .map_err(|error| format!("cannot read the re-score run: {error}"))
    })
    .await
}

/// Asks `done` every second, for at most [`FAN_OUT_LIMIT`].
async fn until_done(
    mut done: impl AsyncFnMut() -> Result<bool, String>,
) -> Result<Duration, String> {
    let started = tokio::time::Instant::now();
    let mut ticks = tokio::time::interval(Duration::from_secs(1));
    while started.elapsed() < FAN_OUT_LIMIT {
        ticks.tick().await;
        if done().await? {
            return Ok(started.elapsed());
        }
    }
    Err(fan_out_overdue())
}

fn fan_out_overdue() -> String {
    format!(
        "the fan-out of the last save did not finish in {} seconds",
        FAN_OUT_LIMIT.as_secs()
    )
}

/// The windows of [`settle_rate`], and the length of each.
const SETTLE_WINDOWS: usize = 5;
const SETTLE_WINDOW: Duration = Duration::from_secs(60);

/// Lets the workers of a running API work through the re-score children that the fan-out of one
/// save left, and prints and returns how many they finished per second in each window and on average, with
/// the children pending at the start and at the end. No budget judges it, and a count that fails
/// leaves it not measured instead of failing the run.
pub async fn settle_rate(pool: &PgPool) -> SettleOutcome {
    let counted = settle(async || {
        sqlx::query_as::<_, (i64, i64)>(
            "SELECT count(*) FILTER (WHERE state IN ('pending', 'in_progress')),
                 count(*) FILTER (WHERE state = 'succeeded')
             FROM underway.task WHERE task_queue_name = 'fit.rescore_application'",
        )
        .fetch_one(pool)
        .await
        .map_err(|error| format!("cannot count the re-score children: {error}"))
    })
    .await;
    let settled = match counted {
        Ok(settled) => settled,
        Err(not_measured) => {
            eprintln!("re-score children after one save: not measured: {not_measured}");
            return SettleOutcome::NotMeasured { not_measured };
        }
    };
    for (window, rate) in (1..).zip(&settled.rates) {
        eprintln!("re-score children after one save, minute {window}: {rate:.1}/s");
    }
    eprintln!(
        "re-score children after one save, mean of {SETTLE_WINDOWS} minutes: {:.1}/s, \
         {} pending at the start, {} at the end",
        settled.mean, settled.pending_start, settled.pending_end,
    );
    SettleOutcome::Measured(settled)
}

/// Reads `count`, the pending and the finished children, at the edges of each window.
async fn settle(
    mut count: impl AsyncFnMut() -> Result<(i64, i64), String>,
) -> Result<SettleRate, String> {
    let mut ticks = tokio::time::interval(SETTLE_WINDOW);
    ticks.tick().await;
    let (pending_start, done_start) = count().await?;
    let started = Instant::now();
    let (mut pending_end, mut done_end, mut ended) = (pending_start, done_start, started);
    let mut rates = Vec::with_capacity(SETTLE_WINDOWS);
    for _ in 0..SETTLE_WINDOWS {
        ticks.tick().await;
        let (pending, done) = count().await?;
        let now = Instant::now();
        rates.push((done - done_end) as f64 / (now - ended).as_secs_f64());
        (pending_end, done_end, ended) = (pending, done, now);
    }
    Ok(SettleRate {
        rates,
        mean: (done_end - done_start) as f64 / (ended - started).as_secs_f64(),
        pending_start,
        pending_end,
    })
}

/// What the sessions need to know of the seeded rows.
#[derive(Debug, Clone)]
pub struct Dataset {
    pub unit: Uuid,
    pub job: Uuid,
    /// The job where every application is scored.
    pub scored_job: Uuid,
    cursors: Vec<String>,
    scored_cursors: Vec<String>,
    not_scored_cursors: Vec<Uuid>,
}

/// Seeds the dataset and vacuums it.
pub async fn seed(connection: &mut PgConnection, keys: &DigestKeys) -> Result<(), String> {
    let criteria = [Criterion {
        id: Uuid::from_u128(1),
        name: "Rust".to_owned(),
        description: String::new(),
        weight: 100,
        must_have: false,
    }];
    let criteria: String = criteria_digest(&criteria)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let configuration = embedding_config_digest(ProviderKind::Fake, "fake-embed", 8, None, None);
    let sql = SEED_SQL
        .replace(":criteria_digest", &criteria)
        .replace(":config_digest", &configuration);
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', false)")
        .execute(&mut *connection)
        .await
        .map_err(|error| error.to_string())?;
    seed_addresses(connection, keys).await?;
    sqlx::raw_sql(&sql)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("the seed failed: {error}"))?;
    sqlx::raw_sql("VACUUM (ANALYZE)")
        .execute(&mut *connection)
        .await
        .map_err(|error| error.to_string())?;
    Ok(())
}

/// The digest of each row's email under the run's key, which SQL cannot compute. The API checks
/// it for every Fast Apply and inbound email resume of a page.
async fn seed_addresses(connection: &mut PgConnection, keys: &DigestKeys) -> Result<(), String> {
    let organization: Uuid = sqlx::query_scalar("SELECT md5('ats-load:org')::uuid")
        .fetch_one(&mut *connection)
        .await
        .map_err(|error| error.to_string())?;
    let organization = OrganizationId::from_uuid(organization);
    let numbers: Vec<i32> = (0..ROWS).collect();
    let digests: Vec<Vec<u8>> = numbers
        .iter()
        .map(|i| {
            let email = format!("candidate-{i}@volume.example.test");
            keys.proof_key_digest(organization, ProofKind::Email, &email)
                .as_bytes()
                .to_vec()
        })
        .collect();
    sqlx::query("CREATE TEMPORARY TABLE ats_load_addresses (i int PRIMARY KEY, digest bytea)")
        .execute(&mut *connection)
        .await
        .map_err(|error| error.to_string())?;
    sqlx::query("INSERT INTO ats_load_addresses SELECT * FROM unnest($1::int[], $2::bytea[])")
        .bind(numbers)
        .bind(digests)
        .execute(&mut *connection)
        .await
        .map_err(|error| error.to_string())?;
    Ok(())
}

/// Compares every stored ranking state of both jobs with the full rule (ADR 0016 A11), and
/// returns a failure for each job that differs. With `scores_expected`, a job with no scored row
/// fails too: the comparison would say nothing about the rows the budgets are about.
pub async fn check_states(
    pool: &PgPool,
    keys: &DigestKeys,
    api_key: &str,
    dataset: &Dataset,
    scores_expected: bool,
) -> Result<Vec<String>, String> {
    let scope = api_keys::resolve(pool, api_key, jiff::Timestamp::now())
        .await
        .map_err(|error| error.to_string())?
        .ok_or("the run's API key is refused")?
        .scope;
    let resolver = EnvCredentialResolver::from_lookup(|name| {
        API_ENV
            .iter()
            .find(|(variable, _)| *variable == name)
            .map(|(_, value)| (*value).to_owned())
    })
    .map_err(|error| error.to_string())?;
    let mut failures = Vec::new();
    for job in [dataset.job, dataset.scored_job] {
        let mut tx = TenantTx::begin(pool, &scope)
            .await
            .map_err(|error| error.to_string())?;
        let support = resolver
            .embedding_support(&mut tx, false)
            .await
            .map_err(|error| error.to_string())?;
        let compared = ranking::differences(
            &mut tx,
            keys,
            &support,
            BusinessUnitId::from_uuid(dataset.unit),
            JobId::from_uuid(job),
            jiff::Timestamp::now(),
        )
        .await
        .map_err(|error| error.to_string())?;
        tx.commit().await.map_err(|error| error.to_string())?;
        failures.extend(state_failures(job, &compared, scores_expected));
    }
    Ok(failures)
}

/// Why the run fails on the comparison of one job's stored ranking states with the full rule.
fn state_failures(job: Uuid, compared: &ranking::Comparison, scores_expected: bool) -> Vec<String> {
    let mut failures = Vec::new();
    if scores_expected && compared.scored == 0 {
        failures.push(format!("job {job} has no scored row to compare"));
    }
    if let Some(first) = compared.different.first() {
        failures.push(format!(
            "{} stored ranking states of job {job} differ from the full rule, the first {first}",
            compared.different.len()
        ));
    }
    failures
}

impl Dataset {
    pub async fn load(connection: &mut PgConnection) -> Result<Self, String> {
        let (unit, job): (Uuid, Uuid) = sqlx::query_as(
            "SELECT business_unit_id, id FROM jobs WHERE title = 'Volume large job'",
        )
        .fetch_one(&mut *connection)
        .await
        .map_err(|error| error.to_string())?;
        let scored_job: Uuid =
            sqlx::query_scalar("SELECT id FROM jobs WHERE title = 'Volume scored job'")
                .fetch_one(&mut *connection)
                .await
                .map_err(|error| error.to_string())?;
        let cursors = page_cursors(connection, job).await?;
        let scored_cursors = page_cursors(connection, scored_job).await?;
        let not_scored_cursors: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM (
                 SELECT id, row_number() OVER (ORDER BY id) AS position
                 FROM applications WHERE job_id = $1
             ) numbered WHERE position % $2 = 0",
        )
        .bind(job)
        .bind(CURSOR_EVERY)
        .fetch_all(&mut *connection)
        .await
        .map_err(|error| error.to_string())?;
        if cursors.is_empty() || scored_cursors.is_empty() || not_scored_cursors.is_empty() {
            return Err("the seed holds no rows to page over".to_owned());
        }
        Ok(Self {
            unit,
            job,
            scored_job,
            cursors,
            scored_cursors,
            not_scored_cursors,
        })
    }

    /// The request of the `number`th run of `operation`: the URL below the API's root, and a body
    /// for the save.
    fn request(&self, operation: &str, number: usize) -> (String, Option<String>) {
        let (operation, job, cursors) = match operation.strip_prefix("ranking_scored_") {
            Some("first_page") => ("ranking_first_page", self.scored_job, &self.scored_cursors),
            Some("next_page") => ("ranking_next_page", self.scored_job, &self.scored_cursors),
            Some(_) => ("ranking_preview", self.scored_job, &self.scored_cursors),
            None => (operation, self.job, &self.cursors),
        };
        let job = format!("/v1/business-units/{}/jobs/{job}", self.unit);
        let ranking = format!("{job}/ranking?limit=50");
        match operation {
            "ranking_next_page" => {
                let cursor = &cursors[number % cursors.len()];
                (format!("{ranking}&cursor={cursor}"), None)
            }
            "ranking_preview" => {
                let weights = ["60,40,0", "20,80,0", "50,50,0"][number % 3];
                (format!("{ranking}&weights={weights}"), None)
            }
            "ranking_not_scored_page" => {
                let after = self.not_scored_cursors[number % self.not_scored_cursors.len()];
                (format!("{ranking}&not_scored_cursor={after}"), None)
            }
            "match_settings_save" => {
                let (overall, recent) = [(60, 40), (40, 60)][number % 2];
                let body = format!(
                    r#"{{"weights":{{"overall_skill":{overall},"recent_skill":{recent},"seniority":0}},"recency_window_months":36,"seniority_level":null}}"#
                );
                (format!("{job}/match-settings"), Some(body))
            }
            _ => (ranking, None),
        }
    }
}

/// A cursor after every [`CURSOR_EVERY`] scored rows of the job.
async fn page_cursors(connection: &mut PgConnection, job: Uuid) -> Result<Vec<String>, String> {
    let rows: Vec<(i32, i64, Uuid)> = sqlx::query_as(
        "SELECT fit_raw, micros, application_id FROM (
             SELECT fit_raw, application_id,
                    (extract(epoch FROM application_created_at) * 1000000)::bigint AS micros,
                    row_number() OVER (ORDER BY fit_raw DESC, application_created_at,
                                                application_id) AS position
             FROM application_fit_evaluations WHERE job_id = $1
         ) numbered WHERE position % $2 = 0",
    )
    .bind(job)
    .bind(CURSOR_EVERY)
    .fetch_all(&mut *connection)
    .await
    .map_err(|error| error.to_string())?;
    Ok(rows
        .into_iter()
        .map(|(fit, micros, application)| cursor(fit, micros, application))
        .collect())
}

/// The cursor a later page reads after: base64url of the score, the `created_at` in microseconds
/// and the application ID.
pub fn cursor(fit: i32, created_micros: i64, application: Uuid) -> String {
    let mut bytes = [0u8; 28];
    bytes[..4].copy_from_slice(&fit.to_be_bytes());
    bytes[4..12].copy_from_slice(&created_micros.to_be_bytes());
    bytes[12..].copy_from_slice(application.as_bytes());
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Runs `operations` requests of one operation over `sessions` concurrent closed loops. With
/// `pace`, each session is a person of the paced mode, whose pass started at that instant.
pub async fn drive(
    dataset: &Dataset,
    base_url: &str,
    key: &str,
    operation: &'static str,
    sessions: usize,
    operations: u64,
    pace: Option<Instant>,
) -> Result<Tally, String> {
    let client = reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .pool_max_idle_per_host(sessions)
        .build()
        .map_err(|error| format!("cannot build the HTTP client: {error}"))?;
    let dataset = std::sync::Arc::new(dataset.clone());
    let mut handles = Vec::new();
    for session in 0..sessions {
        let share = operations / sessions as u64
            + u64::from((session as u64) < operations % sessions as u64);
        let (client, dataset) = (client.clone(), dataset.clone());
        let (base, key) = (base_url.to_owned(), key.to_owned());
        handles.push(tokio::spawn(async move {
            let mut tally = Tally::default();
            for step in 0..share as usize {
                let planned = match pace {
                    Some(start) => Some(paced::wait(start, session, step as u64).await),
                    None => None,
                };
                let (path, body) = dataset.request(operation, session + step * sessions);
                let url = format!("{base}{path}");
                let request = match body {
                    Some(body) => client
                        .put(url)
                        .header("content-type", "application/json")
                        .body(body),
                    None => client.get(url),
                };
                let outcome = match request.bearer_auth(&key).send().await {
                    Ok(response) => {
                        let status = response.status();
                        match response.bytes().await {
                            Ok(_) if status.is_success() => Ok(()),
                            Ok(_) => Err(format!("{operation}: status {status}")),
                            Err(error) => Err(format!("{operation}: {error}")),
                        }
                    }
                    Err(error) => Err(format!("{operation}: {error}")),
                };
                *tally.requests.entry(operation).or_default() += 1;
                if let (Some(planned), Ok(())) = (planned, &outcome) {
                    let micros = planned.elapsed().as_micros() as u64;
                    tally.planned_us.entry(operation).or_default().push(micros);
                }
                if let Err(error) = outcome {
                    *tally.errors.entry(operation).or_default() += 1;
                    if tally.samples.len() < 10 && !tally.samples.contains(&error) {
                        tally.samples.push(error);
                    }
                }
            }
            tally
        }));
    }
    let mut total = Tally::default();
    for handle in handles {
        total.merge(
            handle
                .await
                .map_err(|error| format!("a session panicked: {error}"))?,
        );
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cursor_is_the_one_the_product_reads() {
        let written = cursor(734, 1_796_000_000_123_456, Uuid::from_u128(7));
        let read = ats_core::fit::ranking::RankCursor::decode(&written).expect("a cursor");
        assert_eq!(read.encode(), written);
    }

    #[test]
    fn a_stored_ranking_state_that_differs_from_the_full_rule_fails_the_run() {
        let job = Uuid::from_u128(1);
        let mut compared = ranking::Comparison {
            different: Vec::new(),
            scored: 3,
        };
        assert!(state_failures(job, &compared, true).is_empty());
        compared.different = vec![Uuid::from_u128(7), Uuid::from_u128(8)];
        assert_eq!(
            state_failures(job, &compared, true),
            [format!(
                "2 stored ranking states of job {job} differ from the full rule, the first {}",
                Uuid::from_u128(7)
            )]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_fan_out_over_ten_minutes_fails_the_run() {
        let started = tokio::time::Instant::now();
        assert_eq!(
            until_done(async || Ok(false)).await,
            Err("the fan-out of the last save did not finish in 600 seconds".to_owned())
        );
        assert_eq!(started.elapsed(), Duration::from_secs(600));
        let started = tokio::time::Instant::now();
        let took = until_done(async || Ok(started.elapsed() >= Duration::from_secs(599))).await;
        assert_eq!(took, Ok(Duration::from_secs(599)));
    }

    #[tokio::test(start_paused = true)]
    async fn the_settle_rate_of_a_save_is_measured_in_five_windows_of_one_minute() {
        // The workers finish 1 child a second in the first minute and 2 a second after it.
        let started = Instant::now();
        let finished = || {
            let secs = started.elapsed().as_secs() as i64;
            secs.min(60) + 2 * (secs - 60).max(0)
        };
        let settled = settle(async || Ok((1_000 - finished(), finished())))
            .await
            .expect("counts");
        assert_eq!(settled.rates, [1.0, 2.0, 2.0, 2.0, 2.0]);
        assert_eq!(settled.mean, 1.8);
        assert_eq!((settled.pending_start, settled.pending_end), (1_000, 460));
    }

    #[tokio::test]
    async fn a_count_that_fails_leaves_the_settle_rate_not_measured_with_its_error() {
        let pool = PgPool::connect_lazy("postgres://localhost/unused").expect("a URL");
        pool.close().await;
        let outcome = serde_json::to_value(settle_rate(&pool).await).expect("JSON");
        let error = outcome["not_measured"].as_str().expect("an error");
        assert!(
            error.starts_with("cannot count the re-score children: "),
            "{error}"
        );
    }

    #[test]
    fn the_budgets_are_the_ones_of_the_spec() {
        let budgets = crate::budgets::Budgets::parse(BUDGETS_JSON).unwrap();
        assert_eq!(budgets.p95_ms["ranking_first_page"], 150);
        assert_eq!(budgets.p95_ms["ranking_next_page"], 100);
        assert_eq!(budgets.p95_ms["ranking_preview"], 400);
        assert_eq!(budgets.p95_ms["ranking_not_scored_page"], 100);
        assert_eq!(budgets.p95_ms["ranking_scored_first_page"], 150);
        assert_eq!(budgets.p95_ms["ranking_scored_next_page"], 100);
        assert_eq!(budgets.p95_ms["ranking_scored_preview"], 400);
        assert_eq!(budgets.p95_ms["match_settings_save"], 150);
        assert_eq!(budgets.p95_ms.len(), OPERATIONS.len());
    }
}
