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
use crate::daily;
use crate::locks;
use crate::paced::{self, Paced};
use crate::probe::{Probe, Sampler};
use crate::report::{
    HeapFetches, OperationResult, OperationSpec, Report, Runner, SlowestStatement, Tally, evaluate,
    evaluate_unjudged,
};
use crate::scenario::{analytics, imports, match_ranking, pipeline_board};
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
    /// `match-ranking` only: run just the paced pass of this operation.
    pub only: Option<String>,
    /// `match-ranking` only: the tasks the paced save enqueues wait a day, so none runs.
    pub hold_tasks: bool,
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
            only: None,
            hold_tasks: false,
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
                "--only" => options.only = Some(value.clone()),
                "--hold-tasks" => options.hold_tasks = value == "on",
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
        imports::NAME => (imports::BUDGETS_JSON, &[]),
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
    // The import reads its file back from object storage: the run's own, removed after it.
    let files = std::env::temp_dir().join(format!("ats-load-files-{}", Uuid::new_v4()));
    let files_root = files.to_string_lossy().into_owned();
    let import_env = [
        ("STORAGE_BACKEND", "local"),
        ("STORAGE_LOCAL_ROOT", files_root.as_str()),
        ("STORAGE_SIGNING_KEY", digest_key.as_str()),
        ("PUBLIC_ORIGIN", imports::ORIGIN),
    ];
    let env = if options.scenario == imports::NAME {
        &import_env[..]
    } else {
        env
    };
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
    // Now that the API has migrated the database, and before anything is measured.
    hold_daily_jobs(&options.database_url).await?;
    let outcome = if options.scenario == match_ranking::NAME {
        measure_ranking(&options, &budgets, &mut api, &settings).await
    } else if options.scenario == analytics::NAME {
        measure_analytics(&options, &budgets, &mut api, &settings).await
    } else if options.scenario == imports::NAME {
        measure_imports(&options, &budgets).await
    } else {
        measure(&options, &budgets, &mut api, &settings).await
    };
    api.stop();
    // Only the import scenario makes the directory.
    let _ = std::fs::remove_dir_all(&files);
    let mut report = outcome?;
    report.held_daily_jobs = daily::HELD.iter().map(|job| job.queue).collect();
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

async fn hold_daily_jobs(database_url: &str) -> Result<(), String> {
    let pool = sqlx::PgPool::connect(database_url)
        .await
        .map_err(|error| format!("cannot connect to the database: {error}"))?;
    let held = daily::hold(&pool).await;
    pool.close().await;
    held
}

/// The requests of the board's paced pass: 10 minutes at 5 a second, so that even the bulk moves,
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
    let (mut paced_rows, mut without_pause) = (Vec::new(), Vec::new());
    let mut elapsed = 0.0;
    let mut cpu = None;
    let mut blocking = Vec::new();
    let mut settle_rate = None;
    for spec in &match_ranking::OPERATIONS {
        if options
            .only
            .as_deref()
            .is_some_and(|only| only != spec.name)
        {
            continue;
        }
        let save = spec.name == "match_settings_save";
        let only = Budgets {
            p95_ms: budgets
                .p95_ms
                .iter()
                .filter(|(name, _)| *name == spec.name)
                .map(|(name, budget)| (name.clone(), *budget))
                .collect(),
            ..budgets.clone()
        };
        let specs = std::slice::from_ref(spec);
        if options.only.is_some() {
            // Only the paced pass below.
        } else if save {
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
        // The paced pass, which the budgets judge.
        if save && options.hold_tasks {
            match_ranking::hold_tasks(&pool).await?;
        }
        let locks = match save {
            true => Some(locks::Sampler::start(&connect_options).await?),
            false => None,
        };
        let pass = load.paced(spec.name, share).await?;
        if let Some(locks) = locks {
            blocking = locks.stop().await?;
        }
        if save && options.hold_tasks {
            match_ranking::release_tasks(&pool).await?;
        }
        let (result, failed) = pass.load.judge(specs, &only);
        results.extend(result);
        failures.extend(failed);
        failures.extend(samples(&pass.load.tally));
        paced_rows.extend(pass.rows);
        if save {
            match_ranking::drop_tasks(&pool).await?;
        }
        if options.only.is_some() {
            // No pass without a pause ran: the report has no CPU table of one.
            (elapsed, cpu) = (0.0, Some(Vec::new()));
            continue;
        }
        // The pass without a pause: information, apart from its errors.
        let pass = load
            .pass(spec.name, "without a pause", options.sessions, share)
            .await?;
        // The report shows the CPU of the slowest of these passes.
        if pass.took > elapsed {
            (elapsed, cpu) = (pass.took, Some(pass.cpu));
        }
        let (result, failed) = pass.load.judge(specs, &only);
        without_pause.extend(result);
        failures.extend(failed);
        failures.extend(samples(&pass.load.tally));
        probes.push(pass.probe);
        if save {
            match_ranking::drop_tasks(&pool).await?;
            let pass = load.pass(spec.name, "one session", 1, one).await?;
            failures.extend(pass.errors());
            probes.push(pass.probe);
            match_ranking::drop_tasks(&pool).await?;
        }
    }
    if options.only.is_none() {
        failures.extend(
            match_ranking::check_states(&pool, &keys, key.expose(), &dataset, false).await?,
        );
    }
    if options.only.is_none() {
        let mut workers = ApiProcess::start(settings, Duration::from_secs(300))?;
        let saved = match match_ranking::fresh_save(&dataset, &base, key.expose()).await {
            Ok(()) => match_ranking::fan_out_finished(&mut connection, dataset.job).await,
            Err(failure) => Err(failure),
        };
        match saved {
            Ok(took) => {
                eprintln!("fan-out finished after {:.1} s", took.as_secs_f64());
                // Information only: the children of this save, on a queue that held no others.
                settle_rate = Some(match_ranking::settle_rate(&pool).await);
            }
            Err(failure) => failures.push(failure),
        }
        workers.stop();
        failures.extend(
            match_ranking::check_states(&pool, &keys, key.expose(), &dataset, false).await?,
        );
    }
    Ok(Report {
        scenario: options.scenario.clone(),
        runner: load.runner,
        seed: options.seed,
        sessions: options.sessions,
        operations: options.operations,
        elapsed_secs: elapsed,
        held_daily_jobs: Vec::new(),
        results,
        heap_fetches: Vec::new(),
        settle_rate,
        cpu: cpu.ok_or("no phase ran")?,
        slowest_statement: None,
        probes,
        blocking,
        paced: paced_rows,
        without_pause,
        passed: failures.is_empty(),
        failures,
    })
}

fn samples(tally: &Tally) -> impl Iterator<Item = String> + '_ {
    tally
        .samples
        .iter()
        .map(|sample| format!("error sample: {sample}"))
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
    load: UnjudgedPass,
    cpu: Vec<CpuTime>,
    took: f64,
}

/// A load whose latencies the budgets judge: people at work, or a dashboard alone.
struct JudgedPass {
    tally: Tally,
    requests: Vec<RequestLine>,
}

impl JudgedPass {
    fn judge(
        &self,
        specs: &[OperationSpec],
        budgets: &Budgets,
    ) -> (Vec<OperationResult>, Vec<String>) {
        evaluate(specs, budgets, &self.requests, &self.tally)
    }
}

/// A load without a pause: its latencies are reported and not judged.
struct UnjudgedPass {
    tally: Tally,
    requests: Vec<RequestLine>,
}

impl UnjudgedPass {
    fn judge(
        &self,
        specs: &[OperationSpec],
        budgets: &Budgets,
    ) -> (Vec<OperationResult>, Vec<String>) {
        evaluate_unjudged(specs, budgets, &self.requests, &self.tally)
    }
}

/// One operation under the paced load.
struct PacedPass {
    load: JudgedPass,
    rows: Vec<Paced>,
}

impl Pass {
    fn errors(&self) -> Vec<String> {
        let count: u64 = self.load.tally.errors.values().sum();
        (count > 0)
            .then(|| {
                format!(
                    "{} ({}) had {count} errors: {:?}",
                    self.probe.operation, self.probe.pass, self.load.tally.samples
                )
            })
            .into_iter()
            .collect()
    }
}

impl RankingLoad<'_> {
    /// A pass with one session also logs each statement, for its time; a pass without a pause runs the
    /// API as it ships.
    async fn pass(
        &self,
        operation: &'static str,
        name: &'static str,
        sessions: usize,
        operations: u64,
    ) -> Result<Pass, String> {
        let mut env = self.settings.env.to_vec();
        if name != "without a pause" {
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
            load: UnjudgedPass { tally, requests },
            cpu,
            took,
        })
    }

    /// One operation under the paced load, on its own API process as it ships.
    async fn paced(&self, operation: &'static str, operations: u64) -> Result<PacedPass, String> {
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
        let requests = api.stop();
        let rows = paced::results(&tally, &cpu);
        Ok(PacedPass {
            load: JudgedPass { tally, requests },
            rows,
        })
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

    let samples_live = crate::scenario::live::drive(
        &mut connection,
        &dataset,
        &format!("http://{}", options.listen_addr),
        key.expose(),
    )
    .await?;
    // Join the live process log reader before starting the mixed workload.
    // Its serial moves must never contribute to single_move latency or counts.
    api.stop();
    let base = format!("http://{}", options.listen_addr);
    let runner = Runner::detect();
    // Reload positions after the live writer's committed moves.
    let dataset = pipeline_board::Dataset::load(&mut connection).await?;
    // The paced mix, which the budgets judge.
    let PacedPass { mut load, rows } =
        paced_board(options, settings, &dataset, &base, key.expose(), &runner).await?;
    crate::scenario::live::record(
        &samples_live,
        &api.commits.lock().expect("commit log"),
        &mut load.requests,
        &mut load.tally,
    )?;
    let (results, mut failures) = load.judge(&pipeline_board::OPERATIONS, budgets);
    failures.extend(samples(&load.tally));
    let (heap, failed) = board_checks(&mut connection, &dataset).await?;
    failures.extend(failed);
    // The pass without a pause: information, apart from its errors and the recounts after it.
    // The moves changed the positions.
    let dataset = pipeline_board::Dataset::load(&mut connection).await?;
    let mut mixed = ApiProcess::start(settings, Duration::from_secs(300))?;
    let cpu_before = Snapshot::take(mixed.pid());
    let started = Instant::now();
    let closed = pipeline_board::drive(
        &dataset,
        &base,
        key.expose(),
        options.sessions,
        options.operations,
        options.seed,
        None,
    )
    .await?;
    let elapsed = started.elapsed();
    let cpu_after = Snapshot::take(mixed.pid());
    let cpu = cpu_after.since(&cpu_before, elapsed.as_secs_f64(), runner.cpus);
    let (operations, mixed_budgets) = without_live(budgets);
    let closed = UnjudgedPass {
        tally: closed,
        requests: mixed.stop(),
    };
    let (without_pause, failed) = closed.judge(&operations, &mixed_budgets);
    failures.extend(failed);
    failures.extend(samples(&closed.tally));
    failures.extend(recounts(&mut connection).await?);
    Ok(Report {
        scenario: options.scenario.clone(),
        runner,
        seed: options.seed,
        sessions: options.sessions,
        operations: options.operations,
        elapsed_secs: elapsed.as_secs_f64(),
        held_daily_jobs: Vec::new(),
        results,
        heap_fetches: heap,
        settle_rate: None,
        cpu,
        slowest_statement: None,
        probes: Vec::new(),
        blocking: Vec::new(),
        paced: rows,
        without_pause,
        passed: failures.is_empty(),
        failures,
    })
}

/// What the database says after the judged pass: the heap fetches of the board's counts that
/// still read an index, reported only, and the recounts that fail the run.
pub async fn board_checks(
    connection: &mut PgConnection,
    dataset: &pipeline_board::Dataset,
) -> Result<(Vec<HeapFetches>, Vec<String>), String> {
    let (heap, mut failures) = pipeline_board::heap_fetches(connection, dataset).await?;
    failures.extend(recounts(connection).await?);
    Ok((heap, failures))
}

/// The stored counts and the card counters against a recount of their rows.
async fn recounts(connection: &mut PgConnection) -> Result<Vec<String>, String> {
    let mismatches = pipeline_board::counter_mismatches(connection).await?;
    let mut failures: Vec<String> = pipeline_board::stored_count_failure(connection)
        .await?
        .into_iter()
        .collect();
    if mismatches != 0 {
        failures.push(format!(
            "{mismatches} applications have a scorecard counter that differs from a recount of their rows"
        ));
    }
    Ok(failures)
}

/// The board's operations and budgets without the live delivery, which needs the live writer's
/// run.
fn without_live(budgets: &Budgets) -> (Vec<OperationSpec>, Budgets) {
    let mut budgets = budgets.clone();
    budgets.p95_ms.remove("live_delivery");
    let operations = pipeline_board::OPERATIONS
        .into_iter()
        .filter(|operation| operation.name != "live_delivery")
        .collect();
    (operations, budgets)
}

/// Runs the board's paced pass on an API process of its own.
async fn paced_board(
    options: &Options,
    settings: &ApiSettings<'_>,
    dataset: &pipeline_board::Dataset,
    base: &str,
    key: &str,
    runner: &Runner,
) -> Result<PacedPass, String> {
    let mut process = ApiProcess::start(settings, Duration::from_secs(300))?;
    let before = Snapshot::take(process.pid());
    let start = tokio::time::Instant::now();
    let tally = pipeline_board::drive(
        dataset,
        base,
        key,
        paced::PEOPLE,
        options.operations.min(PACED_BOARD_OPERATIONS),
        options.seed,
        Some(start),
    )
    .await?;
    let took = start.elapsed().as_secs_f64();
    let used = Snapshot::take(process.pid()).since(&before, took, runner.cpus);
    let requests = process.stop();
    let rows = paced::results(&tally, &used);
    Ok(PacedPass {
        load: JudgedPass { tally, requests },
        rows,
    })
}

/// The file of the largest size through the API and its workers.
async fn measure_imports(options: &Options, budgets: &Budgets) -> Result<Report, String> {
    let connect_options = PgConnectOptions::from_str(&options.database_url)
        .map_err(|_| "DATABASE_URL is not a PostgreSQL URL".to_owned())?;
    let connect = || async {
        PgConnection::connect_with(&connect_options)
            .await
            .map_err(|error| format!("cannot connect to the database: {error}"))
    };
    let mut connection = connect().await?;
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', false)")
        .execute(&mut connection)
        .await
        .map_err(|error| error.to_string())?;
    let base = format!("http://{}", options.listen_addr);
    let started = Instant::now();
    let outcome = imports::measure(connection, connect().await?, &base, budgets).await?;
    Ok(Report {
        scenario: options.scenario.clone(),
        runner: Runner::detect(),
        seed: options.seed,
        sessions: 1,
        operations: imports::ROWS,
        elapsed_secs: started.elapsed().as_secs_f64(),
        held_daily_jobs: Vec::new(),
        results: outcome.results,
        heap_fetches: Vec::new(),
        settle_rate: None,
        cpu: Vec::new(),
        slowest_statement: None,
        probes: Vec::new(),
        blocking: Vec::new(),
        paced: Vec::new(),
        without_pause: Vec::new(),
        passed: outcome.failures.is_empty(),
        failures: outcome.failures,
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
    let alone = JudgedPass { tally, requests };
    let (mut results, mut failures) = alone.judge(&analytics::OPERATIONS, budgets);

    // The board's own budgets on its paced mix, while the dashboard readers stay in closed loops.
    let (board_operations, board_budgets) =
        without_live(&Budgets::parse(pipeline_board::BUDGETS_JSON)?);
    let runner = Runner::detect();
    let mut mixed = ApiProcess::start(settings, Duration::from_secs(300))?;
    let done = Arc::new(AtomicBool::new(false));
    let readers = tokio::spawn({
        let (done, base, key) = (Arc::clone(&done), base.clone(), key.expose().to_owned());
        let large = dataset.large.id;
        async move { analytics::read_until(done, &base, &key, large).await }
    });
    let before = Snapshot::take(mixed.pid());
    let start = tokio::time::Instant::now();
    let board = pipeline_board::drive(
        &dataset,
        &base,
        key.expose(),
        paced::PEOPLE,
        options.operations.min(PACED_BOARD_OPERATIONS),
        options.seed,
        Some(start),
    )
    .await;
    let took = start.elapsed().as_secs_f64();
    let used = Snapshot::take(mixed.pid()).since(&before, took, runner.cpus);
    done.store(true, Ordering::Release);
    failures.extend(
        readers
            .await
            .map_err(|error| format!("the readers panicked: {error}"))??,
    );
    let board = JudgedPass {
        tally: board?,
        requests: mixed.stop(),
    };
    let (board_results, board_failures) = board.judge(&board_operations, &board_budgets);
    let paced_rows = paced::results(&board.tally, &used);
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
    failures.extend(samples(&alone.tally));
    failures.extend(samples(&board.tally));
    Ok(Report {
        scenario: options.scenario.clone(),
        runner,
        seed: options.seed,
        sessions: options.sessions,
        operations: options.operations,
        elapsed_secs: started.elapsed().as_secs_f64(),
        held_daily_jobs: Vec::new(),
        results,
        heap_fetches: Vec::new(),
        settle_rate: None,
        cpu: Vec::new(),
        slowest_statement,
        probes: Vec::new(),
        blocking: Vec::new(),
        paced: paced_rows,
        without_pause: Vec::new(),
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

    /// One operation whose only request took twice its budget.
    fn over_budget() -> (Vec<OperationSpec>, Budgets, Tally, Vec<RequestLine>) {
        let spec = OperationSpec {
            name: "read",
            method: "GET",
            route: "/read",
        };
        let budgets = Budgets::parse(r#"{"scenario":"t","p95_ms":{"read":1}}"#).unwrap();
        let mut tally = Tally::default();
        tally.requests.insert("read", 1);
        let requests = vec![RequestLine {
            method: "GET".to_owned(),
            route: "/read".to_owned(),
            status: 200,
            latency_us: 2_000,
        }];
        (vec![spec], budgets, tally, requests)
    }

    #[test]
    fn the_budgets_judge_a_judged_pass() {
        let (specs, budgets, tally, requests) = over_budget();
        let (_, failures) = JudgedPass { tally, requests }.judge(&specs, &budgets);
        assert_eq!(
            failures,
            ["read p95 2.000 ms is over its budget of 1.000 ms"]
        );
    }

    #[test]
    fn no_budget_judges_the_pass_without_a_pause() {
        let (specs, budgets, tally, requests) = over_budget();
        let (_, failures) = UnjudgedPass { tally, requests }.judge(&specs, &budgets);
        assert!(failures.is_empty(), "{failures:?}");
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
