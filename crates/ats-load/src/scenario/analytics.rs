//! The analytics scenario (analytics spec §10): every dashboard and a drill-down page alone,
//! then the pipeline board's load while sessions read dashboards.
//!
//! The dataset and the load profile are in `scenarios/analytics/README.md`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sqlx::PgConnection;

use crate::api::RequestLine;
use crate::report::{OperationSpec, Tally};

pub const NAME: &str = "analytics";
pub const SEED_SQL: &str = include_str!("../../scenarios/analytics/seed.sql");
pub const BUDGETS_JSON: &str = include_str!("../../scenarios/analytics/budgets.json");
/// Requests of each operation measured alone.
pub const ALONE: u64 = 100;
/// The sessions that read dashboards while the board is measured.
pub const READERS: usize = 5;
const PERIOD: &str = "from=2025-12-01&to=2026-11-30";
const DASHBOARDS: [&str; 4] = ["executive", "jobs_funnel", "sourcing", "talent_privacy"];

/// The operations measured alone. The route is the operation's name: every dashboard is logged
/// under one route template, so each is measured in a process of its own and relabelled.
pub const OPERATIONS: [OperationSpec; 5] = [
    operation("executive"),
    operation("jobs_funnel"),
    operation("sourcing"),
    operation("talent_privacy"),
    operation("drilldown"),
];

const fn operation(name: &'static str) -> OperationSpec {
    OperationSpec {
        name,
        method: "GET",
        route: name,
    }
}

/// Adds what the dashboards read to the seeded board, then vacuums as the board's seed does.
pub async fn seed(connection: &mut PgConnection) -> Result<(), String> {
    sqlx::raw_sql(SEED_SQL)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("the analytics seed failed: {error}"))?;
    for table in [
        "stage_transitions",
        "job_approvals",
        "job_openings",
        "privacy_consents",
        "privacy_requests",
    ] {
        sqlx::raw_sql(&format!("VACUUM (ANALYZE) {table}"))
            .execute(&mut *connection)
            .await
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// The URLs of one operation, sent in turn.
pub fn urls(operation: &str, base_url: &str, large_job: uuid::Uuid) -> Vec<String> {
    let analytics = format!("{base_url}/v1/analytics");
    if operation == "drilldown" {
        let drilldown = format!("{analytics}/drilldown?{PERIOD}");
        return vec![
            format!("{drilldown}&dashboard=executive&widget=funnel&bar=applied"),
            format!("{drilldown}&dashboard=executive&widget=funnel&bar=screening"),
            format!("{drilldown}&dashboard=sourcing&widget=sources&bar=staff&measure=applications"),
            format!(
                "{drilldown}&dashboard=jobs_funnel&widget=funnel&bar=applied&job_id={large_job}"
            ),
        ];
    }
    vec![format!("{analytics}/dashboards/{operation}?{PERIOD}")]
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|error| format!("cannot build the HTTP client: {error}"))
}

async fn get(client: &reqwest::Client, url: &str, key: &str) -> Result<(), String> {
    let response = client
        .get(url)
        .bearer_auth(key)
        .send()
        .await
        .map_err(|error| error.without_url().to_string())?;
    let status = response.status();
    response
        .bytes()
        .await
        .map_err(|error| error.without_url().to_string())?;
    if status.is_success() {
        Ok(())
    } else {
        Err(format!("status {status}"))
    }
}

/// Sends `ALONE` requests of one operation, one at a time.
pub async fn alone(
    operation: &'static str,
    urls: &[String],
    key: &str,
    tally: &mut Tally,
) -> Result<(), String> {
    let client = client()?;
    for url in urls.iter().cycle().take(ALONE as usize) {
        *tally.requests.entry(operation).or_default() += 1;
        if let Err(error) = get(&client, url, key).await {
            *tally.errors.entry(operation).or_default() += 1;
            let sample = format!("{operation}: {error}");
            if tally.samples.len() < 10 && !tally.samples.contains(&sample) {
                tally.samples.push(sample);
            }
        }
    }
    Ok(())
}

/// The log lines of one operation's process, under the operation's name.
pub fn relabel(operation: &str, requests: Vec<RequestLine>) -> impl Iterator<Item = RequestLine> {
    let operation = operation.to_owned();
    requests
        .into_iter()
        .filter(|line| line.route.starts_with("/v1/analytics/"))
        .map(move |line| RequestLine {
            route: operation.clone(),
            ..line
        })
}

/// Reads the dashboards with [`READERS`] sessions until `done`, and returns the errors seen.
pub async fn read_until(
    done: Arc<AtomicBool>,
    base_url: &str,
    key: &str,
    large_job: uuid::Uuid,
) -> Result<Vec<String>, String> {
    let client = client()?;
    let mut readers = Vec::new();
    for reader in 0..READERS {
        let (client, done, key) = (client.clone(), Arc::clone(&done), key.to_owned());
        let urls: Vec<String> = DASHBOARDS
            .iter()
            .flat_map(|dashboard| urls(dashboard, base_url, large_job))
            .collect();
        readers.push(tokio::spawn(async move {
            let mut errors = Vec::new();
            for url in urls.iter().cycle().skip(reader) {
                if done.load(Ordering::Acquire) {
                    break;
                }
                if let Err(error) = get(&client, url, &key).await {
                    errors.push(format!("a dashboard read under load: {error}"));
                    break;
                }
            }
            errors
        }));
    }
    let mut errors = Vec::new();
    for reader in readers {
        errors.extend(
            reader
                .await
                .map_err(|error| format!("a reader panicked: {error}"))?,
        );
    }
    Ok(errors)
}
