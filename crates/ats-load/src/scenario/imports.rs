//! The import scenario (ADR 0024, "Budgets"): a file of the largest size into an empty unit, then
//! the same file again.
//!
//! The dataset and what is judged are in `scenarios/imports/README.md`.

use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use ats_core::auth::sessions::SessionToken;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::budgets::Budgets;
use crate::report::OperationResult;

pub const NAME: &str = "imports";
pub const SEED_SQL: &str = include_str!("../../scenarios/imports/seed.sql");
pub const BUDGETS_JSON: &str = include_str!("../../scenarios/imports/budgets.json");
/// The most records one file holds (migration importer spec §6.1).
pub const ROWS: u64 = 50_000;
pub const ORIGIN: &str = "https://volume.example.test";
const BOUNDARY: &str = "ats-load-import";
const POLL: Duration = Duration::from_millis(500);
const SAMPLE: Duration = Duration::from_millis(100);
/// A step that is this many times over its budget is not waited for.
const PATIENCE: u64 = 2;

/// The age of the oldest transaction that holds a write lock on what the importer writes.
const OLDEST_WRITE: &str = "
    SELECT coalesce(max(extract(epoch FROM clock_timestamp() - a.xact_start) * 1000000), 0)::bigint
    FROM pg_stat_activity a
    WHERE a.datname = current_database() AND EXISTS (
        SELECT 1 FROM pg_locks l
        WHERE l.pid = a.pid AND l.mode = 'RowExclusiveLock'
          AND l.relation IN ('import_batches'::regclass, 'import_rows'::regclass,
                             'candidates'::regclass))";

/// What the run measured, and what of it failed.
pub struct Outcome {
    pub results: Vec<OperationResult>,
    pub failures: Vec<String>,
}

/// The file: `ROWS` people who apply to the one job.
pub fn file(rows: u64) -> String {
    let mut file = String::from("name,email,job\n");
    for row in 0..rows {
        let _ = writeln!(
            file,
            "Volume Person {row},person-{row}@volume.example.test,Volume job"
        );
    }
    file
}

fn result(
    name: &str,
    took_us: u64,
    budgets: &Budgets,
    failures: &mut Vec<String>,
) -> OperationResult {
    let budget = budgets.p95_micros(name);
    let within_budget = budget.is_some_and(|budget| took_us <= budget);
    if !within_budget {
        failures.push(format!(
            "{name} took {} ms, over its budget",
            took_us / 1000
        ));
    }
    OperationResult {
        operation: name.to_owned(),
        requests: 1,
        errors: 0,
        p50_us: Some(took_us),
        p95_us: Some(took_us),
        p99_us: Some(took_us),
        budget_p95_us: budget,
        within_budget,
    }
}

fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

/// The person at work: their session and the unit's import routes.
struct Importer {
    client: reqwest::Client,
    base: String,
    cookie: String,
}

impl Importer {
    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        content: Option<(String, Vec<u8>)>,
    ) -> Result<Value, String> {
        let mut request = self
            .client
            .request(method.clone(), format!("{}{path}", self.base))
            .header("cookie", &self.cookie)
            .header("origin", ORIGIN);
        if let Some((content_type, body)) = content {
            request = request.header("content-type", content_type).body(body);
        }
        let response = request
            .send()
            .await
            .map_err(|error| error.without_url().to_string())?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|error| error.without_url().to_string())?;
        if !status.is_success() {
            return Err(format!("{method} {path}: status {status}: {text}"));
        }
        serde_json::from_str(&text).map_err(|error| format!("{method} {path}: {error}"))
    }

    async fn write(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Value,
    ) -> Result<Value, String> {
        let content = ("application/json".to_owned(), body.to_string().into_bytes());
        self.send(method, path, Some(content)).await
    }

    async fn upload(&self, file: &str) -> Result<String, String> {
        let body = format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; \
             filename=\"volume.csv\"\r\n\r\n{file}\r\n--{BOUNDARY}--\r\n"
        );
        let content_type = format!("multipart/form-data; boundary={BOUNDARY}");
        let batch = self
            .send(
                reqwest::Method::POST,
                "",
                Some((content_type, body.into_bytes())),
            )
            .await?;
        Ok(batch["id"]
            .as_str()
            .ok_or("the batch has no id")?
            .to_owned())
    }

    /// Reads the batch until it is `wanted`, and returns it with the time since `since`.
    async fn until(
        &self,
        id: &str,
        passing: &str,
        wanted: &str,
        since: Instant,
        budget_us: Option<u64>,
    ) -> Result<(Value, u64), String> {
        let limit = Duration::from_micros(budget_us.unwrap_or(0).saturating_mul(PATIENCE));
        loop {
            let batch = self
                .send(reqwest::Method::GET, &format!("/{id}"), None)
                .await?;
            let status = batch["status"].as_str().unwrap_or_default();
            if status == wanted {
                return Ok((batch, micros(since.elapsed())));
            }
            if status != passing {
                return Err(format!("the batch is {status}, not {wanted}"));
            }
            if since.elapsed() > limit {
                return Err(format!("the batch is still {status} after {limit:?}"));
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Uploads the file and maps it, and returns the previewed batch and the dry run's time.
    async fn preview(
        &self,
        file: &str,
        job: Uuid,
        budget_us: Option<u64>,
    ) -> Result<(String, Value, u64), String> {
        let id = self.upload(file).await?;
        let started = Instant::now();
        // The inspection is not judged: it has the same patience as the dry run.
        self.until(&id, "inspecting", "needs_mapping", started, budget_us)
            .await?;
        let mapping = json!({
            "expected_mapping_revision": 0,
            "mapping": {
                "fields": { "full_name": 0, "email": 1, "job": 2 },
                "values": { "job": { "Volume job": job } },
            },
        });
        self.write(reqwest::Method::PUT, &format!("/{id}/mapping"), mapping)
            .await?;
        let started = Instant::now();
        let (batch, took) = self
            .until(&id, "validating", "previewed", started, budget_us)
            .await?;
        Ok((id, batch, took))
    }
}

/// Stores a session of the seeded owner. Only its hash is stored.
async fn open_session(connection: &mut PgConnection) -> Result<SessionToken, String> {
    let token = SessionToken::generate();
    sqlx::query(
        "INSERT INTO sessions (id, organization_id, user_id, token_hash, created_at,
                               last_seen_at, idle_expires_at, absolute_expires_at)
         SELECT $1, organization_id, id, $2, now(), now(), now() + interval '12 hours',
                now() + interval '30 days'
         FROM users WHERE email = 'owner@volume.example.test'",
    )
    .bind(Uuid::new_v4())
    .bind(token.hash().to_vec())
    .execute(connection)
    .await
    .map_err(|error| format!("cannot store the session: {error}"))?;
    Ok(token)
}

async fn scalar(connection: &mut PgConnection, sql: &'static str) -> Result<i64, String> {
    sqlx::query_scalar(sql)
        .fetch_one(connection)
        .await
        .map_err(|error| error.to_string())
}

/// Imports the file into the seeded unit, then previews it again. `connection` carries
/// `talvoro.system_access`, and the API that serves `base_url` runs its workers.
pub async fn measure(
    mut connection: PgConnection,
    mut sampler: PgConnection,
    base_url: &str,
    budgets: &Budgets,
) -> Result<Outcome, String> {
    let seeded = scalar(
        &mut connection,
        "SELECT count(*) FROM organizations WHERE slug = 'ats-load-volume'",
    )
    .await?;
    if seeded > 0 {
        return Err("the database is already seeded; use a new database for every run".to_owned());
    }
    sqlx::raw_sql(SEED_SQL)
        .execute(&mut connection)
        .await
        .map_err(|error| format!("the seed failed: {error}"))?;
    let token = open_session(&mut connection).await?;
    let (unit, job): (Uuid, Uuid) =
        sqlx::query_as("SELECT business_unit_id, id FROM jobs WHERE title = 'Volume job'")
            .fetch_one(&mut connection)
            .await
            .map_err(|error| error.to_string())?;
    let importer = Importer {
        client: reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()
            .map_err(|error| format!("cannot build the HTTP client: {error}"))?,
        base: format!("{base_url}/v1/business-units/{unit}/imports"),
        cookie: format!("__Host-veytor_session={}", token.cookie_value()),
    };

    let done = Arc::new(AtomicBool::new(false));
    let longest = Arc::new(AtomicU64::new(0));
    let sampling = tokio::spawn({
        let (done, longest) = (Arc::clone(&done), Arc::clone(&longest));
        async move {
            while !done.load(Ordering::Acquire) {
                let age: i64 = sqlx::query_scalar(OLDEST_WRITE)
                    .fetch_one(&mut sampler)
                    .await
                    .map_err(|error| format!("cannot sample the transactions: {error}"))?;
                longest.fetch_max(u64::try_from(age).unwrap_or(0), Ordering::AcqRel);
                tokio::time::sleep(SAMPLE).await;
            }
            Ok::<(), String>(())
        }
    });

    let mut failures = Vec::new();
    let mut results = Vec::new();
    let file = file(ROWS);
    let (id, batch, took) = importer
        .preview(&file, job, budgets.p95_micros("dry_run"))
        .await?;
    results.push(result("dry_run", took, budgets, &mut failures));

    let confirmation = json!({
        "expected_preview_revision": batch["preview_revision"],
        "confirmation_version": 1,
    });
    importer
        .write(
            reqwest::Method::POST,
            &format!("/{id}/commit"),
            confirmation,
        )
        .await?;
    let (_, took) = importer
        .until(
            &id,
            "committing",
            "completed",
            Instant::now(),
            budgets.p95_micros("commit"),
        )
        .await?;
    results.push(result("commit", took, budgets, &mut failures));
    for (what, sql) in [
        ("candidates", "SELECT count(*) FROM candidates"),
        ("applications", "SELECT count(*) FROM applications"),
    ] {
        let found = scalar(&mut connection, sql).await?;
        if u64::try_from(found) != Ok(ROWS) {
            failures.push(format!("the commit left {found} {what}, not {ROWS}"));
        }
    }

    let (_, again, took) = importer
        .preview(&file, job, budgets.p95_micros("dry_run_again"))
        .await?;
    let created = &again["summary"]["preview"]["create"];
    if created != 0 {
        failures.push(format!("the same file again would create {created} rows"));
    }
    done.store(true, Ordering::Release);
    sampling
        .await
        .map_err(|error| format!("the sampler panicked: {error}"))??;
    results.push(result(
        "write_transaction",
        longest.load(Ordering::Acquire),
        budgets,
        &mut failures,
    ));
    results.push(result("dry_run_again", took, budgets, &mut failures));
    Ok(Outcome { results, failures })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_budgets_are_the_ones_of_the_adr() {
        let budgets = Budgets::parse(BUDGETS_JSON).unwrap();
        assert_eq!(budgets.scenario, NAME);
        assert_eq!(budgets.p95_ms["dry_run"], 2 * 60_000);
        assert_eq!(budgets.p95_ms["commit"], 30 * 60_000);
        assert_eq!(budgets.p95_ms["write_transaction"], 3_000);
    }

    #[test]
    fn a_step_over_its_budget_fails_the_run() {
        let budgets = Budgets::parse(BUDGETS_JSON).unwrap();
        let mut failures = Vec::new();
        assert!(result("write_transaction", 3_000_000, &budgets, &mut failures).within_budget);
        assert!(failures.is_empty());
        assert!(!result("write_transaction", 3_000_001, &budgets, &mut failures).within_budget);
        assert_eq!(failures.len(), 1);
    }

    #[test]
    fn the_file_holds_one_record_for_each_row_and_a_header() {
        assert_eq!(file(3).lines().count(), 4);
    }
}
