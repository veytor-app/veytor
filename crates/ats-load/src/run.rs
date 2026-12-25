//! One run: start the API, seed, load, stop the API, judge.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ats_core::auth::api_keys::ApiKeyToken;
use ats_core::config::DatabaseSettings;
use base64::Engine as _;
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection};
use std::str::FromStr;
use uuid::Uuid;

use crate::api::{ApiProcess, ApiSettings, RequestLine};
use crate::budgets::Budgets;
use crate::cpu::{CpuTime, Snapshot};
use crate::paced::{self, Paced};
use crate::probe::{Probe, Sampler};
use crate::report::{Report, Runner, SlowestStatement, Tally, evaluate};
use crate::scenario::{analytics, match_ranking, pipeline_board};
use crate::stats::percentile;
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
        analytics::NAME => (analytics::BUDGETS_JSON, &[]),
        other => return Err(format!("unknown scenario {other}")),
    };
    let budgets = Budgets::parse(budgets)?;
    // A key for this run only: nothing it protects outlives the throwaway database.
    let digest_key = {
        let mut bytes = Uuid::new_v4().as_bytes().to_vec();
        bytes.extend_from_slice(Uuid::new_v4().as_bytes());
        base64::engine::general_purpose::STANDARD.encode(bytes)
    };
    // Every run keeps the API's log next to its report: a failed run explains itself.
    let log_path = options
        .report_path
        .as_deref()
        .map(|report| Path::new(report).with_file_name("api.log"));
    if let Some(path) = &log_path {
        // Each process of the run appends: start from an empty file.
        std::fs::File::create(path)
            .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    }
    let settings = ApiSettings {
        binary: &options.api_binary,
        database_url: &options.database_url,
        listen_addr: &options.listen_addr,
        db_connections: options.db_connections,
        identity_digest_key: &digest_key,
        env,
        log_path: log_path.as_deref(),
    };
    let mut api = ApiProcess::start(&settings, Duration::from_secs(300))?;
    let outcome = if options.scenario == match_ranking::NAME {
        measure_ranking(&options, &budgets, &mut api, &settings).await
    } else if options.scenario == analytics::NAME {
        measure_analytics(&options, &budgets, &mut api, &settings).await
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

/// The requests of the board's paced pass: 5 minutes at 10 a second, so that even the bulk moves,
/// one request in a hundred, have some 30 samples.
const PACED_BOARD_OPERATIONS: u64 = 3_000;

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
    let load = RankingLoad {
        settings,
        connect_options: &connect_options,
        dataset: &dataset,
        base: &base,
        key: key.expose(),
        runner: Runner::detect(),
    };
    let one = match_ranking::ONE_SESSION_REQUESTS;
    let (mut results, mut failures) = (Vec::new(), Vec::new());
    let mut probes = Vec::new();
    let mut paced_rows = Vec::new();
    let mut elapsed = 0.0;
    let mut cpu = None;
    for spec in &match_ranking::OPERATIONS {
        let save = spec.name == "match_settings_save";
        if save {
            // The paced reads, while the scores are current and the passes of the reads are done.
            for read in match_ranking::OPERATIONS
                .iter()
                .filter(|o| o.method == "GET")
            {
                paced_rows.extend(load.paced(read.name, share).await?);
            }
            // The save makes every stored score stale, so the scored rows are compared, and the
            // reads right after a criteria edit are measured, before it.
            failures.extend(
                match_ranking::check_states(&pool, &keys, key.expose(), &dataset, true).await?,
            );
            match_ranking::rename_criterion(&pool, &dataset, "Rust edited").await?;
            for read in match_ranking::OPERATIONS
                .iter()
                .filter(|o| o.method == "GET")
            {
                let pass = load
                    .pass(read.name, "one session, after a criteria edit", 1, one)
                    .await?;
                failures.extend(pass.errors());
                probes.push(pass.probe);
            }
            match_ranking::rename_criterion(&pool, &dataset, "Rust").await?;
        } else {
            let pass = load.pass(spec.name, "one session", 1, one).await?;
            failures.extend(pass.errors());
            probes.push(pass.probe);
        }
        // The pass that the budgets judge.
        let pass = load
            .pass(spec.name, "loaded", options.sessions, share)
            .await?;
        // The report shows the CPU of the slowest phase.
        if pass.took > elapsed {
            (elapsed, cpu) = (pass.took, Some(pass.cpu));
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
        let (result, failed) = evaluate(
            std::slice::from_ref(spec),
            &only,
            &pass.requests,
            &pass.tally,
        );
        results.extend(result);
        failures.extend(failed);
        failures.extend(
            pass.tally
                .samples
                .iter()
                .map(|s| format!("error sample: {s}")),
        );
        probes.push(pass.probe);
        if save {
            match_ranking::drop_tasks(&pool).await?;
            let pass = load.pass(spec.name, "one session", 1, one).await?;
            failures.extend(pass.errors());
            probes.push(pass.probe);
            match_ranking::drop_tasks(&pool).await?;
            paced_rows.extend(load.paced(spec.name, share).await?);
        }
    }
    failures
        .extend(match_ranking::check_states(&pool, &keys, key.expose(), &dataset, false).await?);
    Ok(Report {
        scenario: options.scenario.clone(),
        runner: load.runner,
        seed: options.seed,
        sessions: options.sessions,
        operations: options.operations,
        elapsed_secs: elapsed,
        results,
        heap_fetches: Vec::new(),
        cpu: cpu.ok_or("no phase ran")?,
        slowest_statement: None,
        probes,
        paced: paced_rows,
        passed: failures.is_empty(),
        failures,
    })
}

/// What every pass of the ranking scenario runs with.
struct RankingLoad<'a> {
    settings: &'a ApiSettings<'a>,
    connect_options: &'a PgConnectOptions,
    dataset: &'a match_ranking::Dataset,
    base: &'a str,
    key: &'a str,
    runner: Runner,
}

/// One operation run on its own API process.
struct Pass {
    probe: Probe,
    tally: Tally,
    requests: Vec<RequestLine>,
    cpu: Vec<CpuTime>,
    took: f64,
}

impl Pass {
    fn errors(&self) -> Vec<String> {
        let count: u64 = self.tally.errors.values().sum();
        (count > 0)
            .then(|| {
                format!(
                    "{} ({}) had {count} errors: {:?}",
                    self.probe.operation, self.probe.pass, self.tally.samples
                )
            })
            .into_iter()
            .collect()
    }
}

impl RankingLoad<'_> {
    /// A pass with one session also logs each statement, for its time; a loaded pass runs the
    /// API as it ships.
    async fn pass(
        &self,
        operation: &'static str,
        name: &'static str,
        sessions: usize,
        operations: u64,
    ) -> Result<Pass, String> {
        let mut env = self.settings.env.to_vec();
        if name != "loaded" {
            env.push(("RUST_LOG", "info,sqlx::query=debug"));
        }
        let settings = ApiSettings {
            env: &env,
            ..*self.settings
        };
        let mut api = ApiProcess::start(&settings, Duration::from_secs(300))?;
        api.statements.lock().expect("the statements").clear();
        let sampler = Sampler::start(self.connect_options).await?;
        let before = Snapshot::take(api.pid());
        let started = Instant::now();
        let tally = match_ranking::drive(
            self.dataset,
            self.base,
            self.key,
            operation,
            sessions,
            operations,
            None,
        )
        .await?;
        let took = started.elapsed().as_secs_f64();
        let cpu = Snapshot::take(api.pid()).since(&before, took, self.runner.cpus);
        let (waits, looked) = sampler.stop().await?;
        let requests = api.stop();
        let mut latencies: Vec<u64> = requests.iter().map(|line| line.latency_us).collect();
        latencies.sort_unstable();
        let (backend_ms, top_waits) = waits.per_request(looked, operations);
        let mut probe = Probe {
            operation: operation.to_owned(),
            pass: name,
            sessions,
            requests: operations,
            p50_us: percentile(&latencies, 50),
            p95_us: percentile(&latencies, 95),
            api_cpu_ms: None,
            postgres_cpu_ms: None,
            load_cpu_ms: None,
            cpu_share_percent: 0.0,
            backend_ms,
            top_waits,
            statements: Vec::new(),
        };
        probe.set_cpu(&cpu);
        probe.set_statements(&api.statements.lock().expect("the statements"));
        Ok(Pass {
            probe,
            tally,
            requests,
            cpu,
            took,
        })
    }

    /// One operation under the paced load, on its own API process as it ships.
    async fn paced(&self, operation: &'static str, operations: u64) -> Result<Vec<Paced>, String> {
        let mut api = ApiProcess::start(self.settings, Duration::from_secs(300))?;
        let before = Snapshot::take(api.pid());
        let start = tokio::time::Instant::now();
        let tally = match_ranking::drive(
            self.dataset,
            self.base,
            self.key,
            operation,
            paced::PEOPLE,
            operations,
            Some(start),
        )
        .await?;
        let took = start.elapsed().as_secs_f64();
        let cpu = Snapshot::take(api.pid()).since(&before, took, self.runner.cpus);
        api.stop();
        Ok(paced::results(&tally, &cpu))
    }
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
        None,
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
    // The paced mode, after everything that is judged. The moves changed the positions.
    let dataset = pipeline_board::Dataset::load(&mut connection).await?;
    let mut process = ApiProcess::start(settings, Duration::from_secs(300))?;
    let before = Snapshot::take(process.pid());
    let start = tokio::time::Instant::now();
    let people = pipeline_board::drive(
        &dataset,
        &format!("http://{}", options.listen_addr),
        key.expose(),
        paced::PEOPLE,
        options.operations.min(PACED_BOARD_OPERATIONS),
        options.seed,
        Some(start),
    )
    .await?;
    let took = start.elapsed().as_secs_f64();
    let used = Snapshot::take(process.pid()).since(&before, took, runner.cpus);
    process.stop();
    let paced_rows = paced::results(&people, &used);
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
        slowest_statement: None,
        probes: Vec::new(),
        paced: paced_rows,
        passed: failures.is_empty(),
        failures,
    })
}

/// Each dashboard and the drill-down alone, then the board's load under dashboard readers.
async fn measure_analytics(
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
    analytics::seed(&mut connection).await?;
    let key = ApiKeyToken::generate();
    pipeline_board::issue_key(&mut connection, &key).await?;
    let dataset = pipeline_board::Dataset::load(&mut connection).await?;
    let base = format!("http://{}", options.listen_addr);
    api.stop();

    let started = Instant::now();
    let mut tally = Tally::default();
    let mut requests = Vec::new();
    for operation in analytics::OPERATIONS {
        let mut process = ApiProcess::start(settings, Duration::from_secs(300))?;
        let urls = analytics::urls(operation.name, &base, dataset.large.id);
        analytics::alone(operation.name, &urls, key.expose(), &mut tally).await?;
        requests.extend(analytics::relabel(operation.name, process.stop()));
    }
    let (mut results, mut failures) = evaluate(&analytics::OPERATIONS, budgets, &requests, &tally);

    // The board's own budgets, without the live delivery that needs the live writer's run.
    let mut board_budgets = Budgets::parse(pipeline_board::BUDGETS_JSON)?;
    board_budgets.p95_ms.remove("live_delivery");
    let board_operations: Vec<_> = pipeline_board::OPERATIONS
        .into_iter()
        .filter(|operation| operation.name != "live_delivery")
        .collect();
    let mut mixed = ApiProcess::start(settings, Duration::from_secs(300))?;
    let done = Arc::new(AtomicBool::new(false));
    let readers = tokio::spawn({
        let (done, base, key) = (Arc::clone(&done), base.clone(), key.expose().to_owned());
        let large = dataset.large.id;
        async move { analytics::read_until(done, &base, &key, large).await }
    });
    let board = pipeline_board::drive(
        &dataset,
        &base,
        key.expose(),
        options.sessions,
        options.operations,
        options.seed,
        None,
    )
    .await;
    done.store(true, Ordering::Release);
    failures.extend(
        readers
            .await
            .map_err(|error| format!("the readers panicked: {error}"))??,
    );
    let board = board?;
    let (board_results, board_failures) =
        evaluate(&board_operations, &board_budgets, &mixed.stop(), &board);
    let limit = DatabaseSettings::DEFAULT_ANALYTICS_STATEMENT_TIMEOUT;
    let slowest_statement = mixed
        .slowest_statement
        .lock()
        .expect("the slowest statement")
        .take()
        .map(|statement| SlowestStatement {
            widget: statement.widget,
            ms: Duration::from_micros(statement.elapsed_us).as_secs_f64() * 1000.0,
            limit_ms: limit.as_secs_f64() * 1000.0,
        });
    results.extend(board_results);
    failures.extend(board_failures);
    for sample in tally.samples.iter().chain(&board.samples) {
        failures.push(format!("error sample: {sample}"));
    }
    Ok(Report {
        scenario: options.scenario.clone(),
        runner: Runner::detect(),
        seed: options.seed,
        sessions: options.sessions,
        operations: options.operations,
        elapsed_secs: started.elapsed().as_secs_f64(),
        results,
        heap_fetches: Vec::new(),
        cpu: Vec::new(),
        slowest_statement,
        probes: Vec::new(),
        paced: Vec::new(),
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
