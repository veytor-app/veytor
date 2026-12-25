//! The match ranking scenario (resume matching spec §6.8): the ranked list, its preview and the
//! save of the match settings on a job of 120,000 applications.
//!
//! The scenario and its choices are in `scenarios/match-ranking/README.md`.

use std::time::{Duration, Instant};

use ats_core::ai::ProviderKind;
use ats_core::fit::score::criteria_digest;
use ats_core::jobs::Criterion;
use ats_core::talent::embedding_config_digest;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::report::{OperationSpec, Tally};

pub const NAME: &str = "match-ranking";
pub const SEED_SQL: &str = include_str!("../../scenarios/match-ranking/seed.sql");
pub const BUDGETS_JSON: &str = include_str!("../../scenarios/match-ranking/budgets.json");
pub const DEFAULT_OPERATIONS: u64 = 2_500;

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

/// In the order they run.
pub const OPERATIONS: [OperationSpec; 5] = [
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
        name: "match_settings_save",
        method: "PUT",
        route: SETTINGS,
    },
];

/// The time the fan-out of the last save may take before the run fails.
const FAN_OUT_LIMIT: Duration = Duration::from_secs(600);

/// Waits until the workers of a running API paged the whole job for its current settings: the
/// 240 batches of §6.8. The answer is the time waited.
pub async fn fan_out_finished(
    connection: &mut PgConnection,
    job: Uuid,
) -> Result<Duration, String> {
    let started = Instant::now();
    let mut ticks = tokio::time::interval(Duration::from_secs(1));
    while started.elapsed() < FAN_OUT_LIMIT {
        ticks.tick().await;
        let done: bool = sqlx::query_scalar(
            "SELECT coalesce(bool_or(r.completed_at IS NOT NULL), false)
             FROM job_rescore_runs r JOIN jobs j ON j.organization_id = r.organization_id
               AND j.id = r.job_id AND j.match_settings_version = r.match_settings_version
             WHERE j.id = $1",
        )
        .bind(job)
        .fetch_one(&mut *connection)
        .await
        .map_err(|error| format!("cannot read the re-score run: {error}"))?;
        if done {
            return Ok(started.elapsed());
        }
    }
    Err(format!(
        "the fan-out of the last save did not finish in {} seconds",
        FAN_OUT_LIMIT.as_secs()
    ))
}

/// What the sessions need to know of the seeded rows.
#[derive(Debug, Clone)]
pub struct Dataset {
    pub unit: Uuid,
    pub job: Uuid,
    cursors: Vec<String>,
    not_scored_cursors: Vec<Uuid>,
}

/// Seeds the dataset and vacuums it.
pub async fn seed(connection: &mut PgConnection) -> Result<(), String> {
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

impl Dataset {
    pub async fn load(connection: &mut PgConnection) -> Result<Self, String> {
        let (unit, job): (Uuid, Uuid) = sqlx::query_as(
            "SELECT business_unit_id, id FROM jobs WHERE title = 'Volume large job'",
        )
        .fetch_one(&mut *connection)
        .await
        .map_err(|error| error.to_string())?;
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
        if rows.is_empty() || not_scored_cursors.is_empty() {
            return Err("the seed holds no rows to page over".to_owned());
        }
        Ok(Self {
            unit,
            job,
            cursors: rows
                .into_iter()
                .map(|(fit, micros, application)| cursor(fit, micros, application))
                .collect(),
            not_scored_cursors,
        })
    }

    /// The request of the `number`th run of `operation`: the URL below the API's root, and a body
    /// for the save.
    fn request(&self, operation: &str, number: usize) -> (String, Option<String>) {
        let job = format!("/v1/business-units/{}/jobs/{}", self.unit, self.job);
        let ranking = format!("{job}/ranking?limit=50");
        match operation {
            "ranking_next_page" => {
                let cursor = &self.cursors[number % self.cursors.len()];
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

/// The cursor a later page reads after: base64url of the score, the `created_at` in microseconds
/// and the application ID.
pub fn cursor(fit: i32, created_micros: i64, application: Uuid) -> String {
    let mut bytes = [0u8; 28];
    bytes[..4].copy_from_slice(&fit.to_be_bytes());
    bytes[4..12].copy_from_slice(&created_micros.to_be_bytes());
    bytes[12..].copy_from_slice(application.as_bytes());
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Runs `operations` requests of one operation over `sessions` concurrent closed loops.
pub async fn drive(
    dataset: &Dataset,
    base_url: &str,
    key: &str,
    operation: &'static str,
    sessions: usize,
    operations: u64,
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
    fn the_budgets_are_the_ones_of_the_spec() {
        let budgets = crate::budgets::Budgets::parse(BUDGETS_JSON).unwrap();
        assert_eq!(budgets.p95_ms["ranking_first_page"], 150);
        assert_eq!(budgets.p95_ms["ranking_next_page"], 100);
        assert_eq!(budgets.p95_ms["ranking_preview"], 400);
        assert_eq!(budgets.p95_ms["ranking_not_scored_page"], 100);
        assert_eq!(budgets.p95_ms["match_settings_save"], 150);
        assert_eq!(budgets.p95_ms.len(), OPERATIONS.len());
    }
}
