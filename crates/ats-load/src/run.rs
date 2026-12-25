//! One run: start the API, seed, load, stop the API, judge.

use std::time::{Duration, Instant};

use ats_core::auth::api_keys::ApiKeyToken;
use base64::Engine as _;
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection};
use std::str::FromStr;
use uuid::Uuid;

use crate::api::{ApiProcess, ApiSettings};
use crate::budgets::Budgets;
use crate::cpu::Snapshot;
use crate::report::{Report, Runner, Tally, evaluate};
use crate::scenario::{match_ranking, pipeline_board};
use ats_core::candidates::identity::DigestKeys;

/// The command line of a run.
#[derive(Debug, Clone)]
pub struct Options {
    pub scenario: String,
    pub api_binary: String,
    pub database_url: String,
    pub report_path: Option<String>,
    pub summary_path: Option<String>,
    pub operations: u64,
    pub sessions: usize,
    pub seed: u64,
    pub listen_addr: String,
    pub db_connections: u32,
}

impl Options {
    pub const DEFAULT_SEED: u64 = 20_261_219;

    /// Parses `run <scenario> --flag value ...`. `env` supplies `DATABASE_URL` and
    /// `ATS_LOAD_API_BIN` when their flags are absent.
    pub fn parse(args: &[String], env: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let mut args = args.iter();
        if args.next().map(String::as_str) != Some("run") {
            return Err("the command is `run`".to_owned());
        }
        let scenario = args.next().ok_or("name a scenario")?.clone();
        let mut options = Self {
            operations: if scenario == match_ranking::NAME {
                match_ranking::DEFAULT_OPERATIONS
            } else {
                pipeline_board::DEFAULT_OPERATIONS
            },
            scenario,
            api_binary: env("ATS_LOAD_API_BIN").unwrap_or_default(),
            database_url: env("DATABASE_URL").unwrap_or_default(),
            report_path: None,
            summary_path: None,
            sessions: pipeline_board::DEFAULT_SESSIONS,
            seed: Self::DEFAULT_SEED,
            listen_addr: "127.0.0.1:8181".to_owned(),
            db_connections: 20,
        };
        while let Some(flag) = args.next() {
            let value = args.next().ok_or_else(|| format!("{flag} needs a value"))?;
            let number = |value: &String| {
                value
                    .parse::<u64>()
                    .map_err(|_| format!("{flag} needs a whole number"))
            };
            match flag.as_str() {
                "--api-bin" => options.api_binary = value.clone(),
                "--database-url" => options.database_url = value.clone(),
                "--report" => options.report_path = Some(value.clone()),
                "--summary" => options.summary_path = Some(value.clone()),
                "--operations" => options.operations = number(value)?,
                "--sessions" => options.sessions = number(value)? as usize,
                "--seed" => options.seed = number(value)?,
                "--listen-addr" => options.listen_addr = value.clone(),
                "--db-connections" => options.db_connections = number(value)? as u32,
                _ => return Err(format!("unknown flag {flag}")),
            }
        }
        if options.api_binary.is_empty() {
            return Err("--api-bin (or ATS_LOAD_API_BIN) is required".to_owned());
        }
        if options.database_url.is_empty() {
            return Err("--database-url (or DATABASE_URL) is required".to_owned());
        }
        if options.sessions == 0 || options.operations < options.sessions as u64 {
            return Err("run at least one operation per session".to_owned());
        }
        Ok(options)
    }
}

/// Runs the scenario and returns its report. `Err` is a failure of the harness itself (the API
/// does not start, the database refuses the seed); a missed budget is a report that did not pass.
pub async fn run(options: Options) -> Result<Report, String> {
    let (budgets, env): (_, &[(&str, &str)]) = match options.scenario.as_str() {
        pipeline_board::NAME => (pipeline_board::BUDGETS_JSON, &[]),
        match_ranking::NAME => (match_ranking::BUDGETS_JSON, &match_ranking::API_ENV),
        other => return Err(format!("unknown scenario {other}")),
    };
    let budgets = Budgets::parse(budgets)?;
    // A key for this run only: nothing it protects outlives the throwaway database.
    let digest_key = {
        let mut bytes = Uuid::new_v4().as_bytes().to_vec();
        bytes.extend_from_slice(Uuid::new_v4().as_bytes());
        base64::engine::general_purpose::STANDARD.encode(bytes)
    };
    let settings = ApiSettings {
        binary: &options.api_binary,
        database_url: &options.database_url,
        listen_addr: &options.listen_addr,
        db_connections: options.db_connections,
        identity_digest_key: &digest_key,
        env,
    };
    let mut api = ApiProcess::start(&settings, Duration::from_secs(300))?;
    let outcome = if options.scenario == match_ranking::NAME {
        measure_ranking(&options, &budgets, &mut api, &settings).await
    } else {
        measure(&options, &budgets, &mut api, &settings).await
    };
    api.stop();
    let report = outcome?;
    if let Some(path) = &options.report_path {
        let json = serde_json::to_string_pretty(&report).map_err(|error| error.to_string())?;
        std::fs::write(path, json).map_err(|error| format!("cannot write {path}: {error}"))?;
    }
    if let Some(path) = &options.summary_path {
        std::fs::write(path, report.markdown())
            .map_err(|error| format!("cannot write {path}: {error}"))?;
    }
    Ok(report)
}

/// One phase per operation, each with its own API process and log (scenario README).
async fn measure_ranking(
    options: &Options,
    budgets: &Budgets,
    api: &mut ApiProcess,
    settings: &ApiSettings<'_>,
) -> Result<Report, String> {
    let connect_options = PgConnectOptions::from_str(&options.database_url)
        .map_err(|_| "DATABASE_URL is not a PostgreSQL URL".to_owned())?;
    let mut connection = PgConnection::connect_with(&connect_options)
        .await
        .map_err(|error| format!("cannot connect to the database: {error}"))?;
    // The API stored the check value of this run's key when it started.
    let pool = sqlx::PgPool::connect_with(connect_options.clone())
        .await
        .map_err(|error| format!("cannot connect to the database: {error}"))?;
    let keys = DigestKeys::load_with(&pool, |name| {
        (name == "IDENTITY_DIGEST_KEY").then(|| settings.identity_digest_key.to_owned())
    })
    .await
    .map_err(|error| error.to_string())?;
    match_ranking::seed(&mut connection, &keys).await?;
    let key = ApiKeyToken::generate();
    pipeline_board::issue_key(&mut connection, &key).await?;
    let dataset = match_ranking::Dataset::load(&mut connection).await?;
    api.stop();

    let share = options.operations / match_ranking::OPERATIONS.len() as u64;
    let base = format!("http://{}", options.listen_addr);
    let runner = Runner::detect();
    let (mut results, mut failures) = (Vec::new(), Vec::new());
    let mut elapsed = 0.0;
    let mut cpu = None;
    for spec in &match_ranking::OPERATIONS {
        // The save makes every stored score stale, so the scored rows are compared before it.
        if spec.name == "match_settings_save" {
            failures.extend(
                match_ranking::check_states(&pool, &keys, key.expose(), &dataset, true).await?,
            );
        }
        let mut phase = ApiProcess::start(settings, Duration::from_secs(300))?;
        let before = Snapshot::take(phase.pid());
        let started = Instant::now();
        let tally = match_ranking::drive(
            &dataset,
            &base,
            key.expose(),
            spec.name,
            options.sessions,
            share,
        )
        .await?;
        let took = started.elapsed().as_secs_f64();
        // The report shows the CPU of the slowest phase.
        let used = Snapshot::take(phase.pid()).since(&before, took, runner.cpus);
        if took > elapsed {
            (elapsed, cpu) = (took, Some(used));
        }
        let only = Budgets {
            p95_ms: budgets
                .p95_ms
                .iter()
                .filter(|(name, _)| *name == spec.name)
                .map(|(name, budget)| (name.clone(), *budget))
                .collect(),
            ..budgets.clone()
        };
        let (result, failed) = evaluate(std::slice::from_ref(spec), &only, &phase.stop(), &tally);
        results.extend(result);
        failures.extend(failed);
        failures.extend(tally.samples.iter().map(|s| format!("error sample: {s}")));
    }
    failures
        .extend(match_ranking::check_states(&pool, &keys, key.expose(), &dataset, false).await?);
    Ok(Report {
        scenario: options.scenario.clone(),
        runner,
        seed: options.seed,
        sessions: options.sessions,
        operations: options.operations,
        elapsed_secs: elapsed,
        results,
        heap_fetches: Vec::new(),
        cpu: cpu.ok_or("no phase ran")?,
        passed: failures.is_empty(),
        failures,
    })
}

async fn measure(
    options: &Options,
    budgets: &Budgets,
    api: &mut ApiProcess,
    settings: &ApiSettings<'_>,
) -> Result<Report, String> {
    let connect_options = PgConnectOptions::from_str(&options.database_url)
        .map_err(|_| "DATABASE_URL is not a PostgreSQL URL".to_owned())?;
    let mut connection = PgConnection::connect_with(&connect_options)
        .await
        .map_err(|error| format!("cannot connect to the database: {error}"))?;
    pipeline_board::seed(&mut connection).await?;
    let key = ApiKeyToken::generate();
    pipeline_board::issue_key(&mut connection, &key).await?;
    let dataset = pipeline_board::Dataset::load(&mut connection).await?;

    let samples = crate::scenario::live::drive(
        &mut connection,
        &dataset,
        &format!("http://{}", options.listen_addr),
        key.expose(),
    )
    .await?;
    // Join the live process log reader before starting the mixed workload.
    // Its serial moves must never contribute to single_move latency or counts.
    api.stop();
    let mut mixed = ApiProcess::start(settings, Duration::from_secs(300))?;
    // Reload positions after the live writer's committed moves.
    let dataset = pipeline_board::Dataset::load(&mut connection).await?;
    let cpu_before = Snapshot::take(mixed.pid());
    let started = Instant::now();
    let mut tally: Tally = pipeline_board::drive(
        &dataset,
        &format!("http://{}", options.listen_addr),
        key.expose(),
        options.sessions,
        options.operations,
        options.seed,
    )
    .await?;
    let elapsed = started.elapsed();
    let cpu_after = Snapshot::take(mixed.pid());
    let runner = Runner::detect();
    let cpu = cpu_after.since(&cpu_before, elapsed.as_secs_f64(), runner.cpus);

    let heap = pipeline_board::heap_fetches(&mut connection, &dataset, budgets).await?;
    let mismatches = pipeline_board::counter_mismatches(&mut connection).await?;
    let stored_counts = pipeline_board::stored_count_failure(&mut connection).await?;
    let mut requests = mixed.stop();
    crate::scenario::live::record(
        &samples,
        &api.commits.lock().expect("commit log"),
        &mut requests,
        &mut tally,
    )?;
    let (results, mut failures) = evaluate(&pipeline_board::OPERATIONS, budgets, &requests, &tally);
    for count in heap.iter().filter(|count| !count.within_limit) {
        failures.push(format!(
            "the matched count of the board, {}, needed {} heap fetches for {} rows counted, over {}%",
            count.count, count.heap_fetches, count.rows_counted, count.limit_percent
        ));
    }
    failures.extend(stored_counts);
    if mismatches != 0 {
        failures.push(format!(
            "{mismatches} applications have a scorecard counter that differs from a recount of their rows"
        ));
    }
    for sample in &tally.samples {
        failures.push(format!("error sample: {sample}"));
    }
    Ok(Report {
        scenario: options.scenario.clone(),
        runner,
        seed: options.seed,
        sessions: options.sessions,
        operations: options.operations,
        elapsed_secs: elapsed.as_secs_f64(),
        results,
        heap_fetches: heap,
        cpu,
        passed: failures.is_empty(),
        failures,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn the_environment_fills_the_binary_and_the_database() {
        let env = |name: &str| match name {
            "DATABASE_URL" => Some("postgres://x/y".to_owned()),
            "ATS_LOAD_API_BIN" => Some("/bin/api".to_owned()),
            _ => None,
        };
        let options = Options::parse(&args(&["run", "pipeline-board"]), env).unwrap();
        assert_eq!(options.api_binary, "/bin/api");
        assert_eq!(options.database_url, "postgres://x/y");
        assert_eq!(options.sessions, 50);
        assert_eq!(options.seed, Options::DEFAULT_SEED);
    }

    #[test]
    fn a_bad_command_line_is_refused() {
        let none = |_: &str| None;
        assert!(Options::parse(&args(&["go"]), none).is_err());
        assert!(Options::parse(&args(&["run", "pipeline-board"]), none).is_err());
        assert!(
            Options::parse(
                &args(&[
                    "run",
                    "pipeline-board",
                    "--api-bin",
                    "a",
                    "--database-url",
                    "d",
                    "--sessions",
                    "0"
                ]),
                none
            )
            .is_err()
        );
        assert!(
            Options::parse(
                &args(&[
                    "run",
                    "pipeline-board",
                    "--api-bin",
                    "a",
                    "--database-url",
                    "d",
                    "--wat",
                    "1"
                ]),
                none
            )
            .is_err()
        );
    }
}
