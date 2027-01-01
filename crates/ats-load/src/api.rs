//! The built API as a child process, and the per-request lines of its log.
//!
//! The server-side latency of a request is the `latency_us` field of the `request` line the API
//! logs with the route template and the status, never a path value (`ats-api`, `log_request`). The
//! runner starts the API itself, so it reads those lines from the child's standard error.

use base64::Engine as _;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::probe::Statements;

/// One logged request: no path value, no query, no body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestLine {
    pub method: String,
    pub route: String,
    pub status: u16,
    pub latency_us: u64,
}

/// Parses a `request` line of the API's log: `... request method=GET route="/v1/..." status=200
/// latency_ms=3 latency_us=3412 trace_id=...`. `None` for any other line.
pub fn parse_request_line(line: &str) -> Option<RequestLine> {
    let (_, fields) = line.split_once(" request ")?;
    let field = |name: &str| {
        fields
            .split_whitespace()
            .find_map(|token| token.strip_prefix(name)?.strip_prefix('='))
            .map(|value| value.trim_matches('"'))
    };
    Some(RequestLine {
        method: field("method")?.to_owned(),
        route: if field("filtered") == Some("true") {
            format!("{}#filtered", field("route")?)
        } else {
            field("route")?.to_owned()
        },
        status: field("status")?.parse().ok()?,
        latency_us: field("latency_us")?.parse().ok()?,
    })
}

/// One analytics statement the API ran, as the API timed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatementTime {
    pub widget: String,
    pub elapsed_us: u64,
}

/// Parses an `analytics_statement` debug line: `... analytics_statement: ran widget="sources"
/// elapsed_us=4100000`. `None` for any other line.
fn parse_statement_line(line: &str) -> Option<StatementTime> {
    let (_, fields) = line.split_once(" analytics_statement: ")?;
    let field = |name: &str| {
        fields
            .split_whitespace()
            .find_map(|token| token.strip_prefix(name)?.strip_prefix('='))
            .map(|value| value.trim_matches('"'))
    };
    Some(StatementTime {
        widget: field("widget")?.to_owned(),
        elapsed_us: field("elapsed_us")?.parse().ok()?,
    })
}

/// Parses a `sqlx::query` debug line: the statement's first words and its time in seconds.
fn parse_query_line(line: &str) -> Option<(&str, f64)> {
    let (_, fields) = line.split_once(" sqlx::query: ")?;
    let summary = fields.split_once("summary=\"")?.1.split_once('"')?.0;
    let secs = fields.rsplit_once("elapsed_secs=")?.1;
    Some((summary, secs.split_whitespace().next()?.parse().ok()?))
}

/// Reads the API's log to its end: a request line into `requests`, the slowest statement line into
/// `slowest`, every other line into `log`.
fn drain(
    source: impl BufRead,
    requests: &Mutex<Vec<RequestLine>>,
    commits: &Mutex<Vec<u64>>,
    slowest: &Mutex<Option<StatementTime>>,
    statements: &Mutex<Statements>,
    serving: &Sender<()>,
    mut log: Option<impl Write>,
) {
    let mut tail: Vec<String> = Vec::new();
    for line in source.lines().map_while(Result::ok) {
        if let Some(us) = line
            .split_whitespace()
            .find_map(|s| s.strip_prefix("commit_started_us=")?.parse::<u64>().ok())
        {
            commits.lock().expect("commit log").push(us);
        }
        if let Some(request) = parse_request_line(&line) {
            requests.lock().expect("the log sink").push(request);
            continue;
        }
        if let Some((summary, secs)) = parse_query_line(&line) {
            let mut statements = statements.lock().expect("the statements");
            let (runs, total) = statements.entry(summary.to_owned()).or_default();
            *runs += 1;
            *total += secs;
            // sqlx logs a slow statement as a warning, which a failed run has to show.
            // The level stands alone: a span, for example a worker task's, comes before the target.
            if line.split_whitespace().nth(1) != Some("WARN") {
                continue;
            }
        }
        if let Some(statement) = parse_statement_line(&line) {
            let mut slowest = slowest.lock().expect("the slowest statement");
            if slowest
                .as_ref()
                .is_none_or(|seen| seen.elapsed_us < statement.elapsed_us)
            {
                *slowest = Some(statement);
            }
            continue;
        }
        if line.contains("serving") {
            let _ = serving.send(());
        }
        // The file explains a failed run; the run itself does not depend on it.
        if let Some(file) = &mut log
            && let Err(error) = writeln!(file, "{line}")
        {
            eprintln!("ats-load: cannot write the API log: {error}");
            log = None;
        }
        if tail.len() == 20 {
            tail.remove(0);
        }
        tail.push(line);
    }
    // The API exited: say why when nobody saw it serve.
    for line in tail {
        eprintln!("api: {line}");
    }
}

/// The API and what it logged.
pub struct ApiProcess {
    child: Child,
    pub commits: Arc<Mutex<Vec<u64>>>,
    pub slowest_statement: Arc<Mutex<Option<StatementTime>>>,
    requests: Arc<Mutex<Vec<RequestLine>>>,
    reader: Option<JoinHandle<()>>,
    pub statements: Arc<Mutex<Statements>>,
}

/// How the API is started.
#[derive(Clone, Copy)]
pub struct ApiSettings<'a> {
    pub binary: &'a str,
    pub database_url: &'a str,
    pub listen_addr: &'a str,
    pub db_connections: u32,
    /// `IDENTITY_DIGEST_KEY`, base64 of at least 16 bytes: the API refuses to start without one.
    pub identity_digest_key: &'a str,
    /// What a scenario adds to the environment.
    pub env: &'a [(&'a str, &'a str)],
    /// A file that gets every line of the log that is not a request, appended.
    pub log_path: Option<&'a Path>,
}

impl ApiProcess {
    /// Starts the API, which migrates the database, and returns once it logs that it serves.
    pub fn start(settings: &ApiSettings<'_>, ready_within: Duration) -> Result<Self, String> {
        let log = settings
            .log_path
            .map(|path| {
                File::options()
                    .create(true)
                    .append(true)
                    .open(path)
                    .map_err(|error| format!("cannot open {}: {error}", path.display()))
            })
            .transpose()?;
        let mut child = Command::new(settings.binary)
            .arg("serve")
            .env("DATABASE_URL", settings.database_url)
            .env("VEYTOR_LISTEN_ADDR", settings.listen_addr)
            .env(
                "VEYTOR_DB_MAX_CONNECTIONS",
                settings.db_connections.to_string(),
            )
            .env("IDENTITY_DIGEST_KEY", settings.identity_digest_key)
            .env(
                "SPAM_NETWORK_KEY",
                // 32 random bytes, base64: nothing they protect outlives the run's database.
                base64::engine::general_purpose::STANDARD.encode(
                    [uuid::Uuid::new_v4(), uuid::Uuid::new_v4()]
                        .map(uuid::Uuid::into_bytes)
                        .concat(),
                ),
            )
            .env(
                "RUST_LOG",
                "info,pipeline_commit=debug,analytics_statement=debug",
            )
            .env(
                "PIPELINE_CURSOR_KEY",
                ats_core::auth::sessions::SessionToken::generate().cookie_value(),
            )
            .env(
                "SCHEDULING_LINK_KEY",
                ats_core::auth::sessions::SessionToken::generate().cookie_value(),
            )
            .env(
                "OFFER_LINK_KEY",
                ats_core::auth::sessions::SessionToken::generate().cookie_value(),
            )
            .env(
                "TALENT_SEARCH_CURSOR_KEY",
                ats_core::auth::sessions::SessionToken::generate().cookie_value(),
            )
            .env("NO_COLOR", "1")
            .envs(settings.env.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("cannot start the API at {}: {error}", settings.binary))?;
        let stderr = child.stderr.take().ok_or("the API has no standard error")?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (serving_tx, serving_rx) = mpsc::channel::<()>();
        let sink = Arc::clone(&requests);
        let commits = Arc::new(Mutex::new(Vec::new()));
        let timestamps = Arc::clone(&commits);
        let slowest_statement = Arc::new(Mutex::new(None));
        let slowest = Arc::clone(&slowest_statement);
        let statements = Arc::new(Mutex::new(Statements::new()));
        let queries = Arc::clone(&statements);
        let reader = std::thread::spawn(move || {
            let source = BufReader::new(stderr);
            drain(
                source,
                &sink,
                &timestamps,
                &slowest,
                &queries,
                &serving_tx,
                log,
            );
        });
        let mut api = Self {
            child,
            commits,
            slowest_statement,
            requests,
            reader: Some(reader),
            statements,
        };
        match wait_for_serving(&serving_rx, ready_within) {
            Ok(()) => Ok(api),
            Err(error) => {
                api.stop();
                Err(error)
            }
        }
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Stops the API and returns every request it logged. The reader ends when the child's
    /// standard error closes, so every line is in the result.
    pub fn stop(&mut self) -> Vec<RequestLine> {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        std::mem::take(&mut *self.requests.lock().expect("the log sink"))
    }
}

impl Drop for ApiProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn wait_for_serving(serving: &Receiver<()>, within: Duration) -> Result<(), String> {
    match serving.recv_timeout(within) {
        Ok(()) => Ok(()),
        Err(RecvTimeoutError::Timeout) => Err("the API did not start serving in time".to_owned()),
        Err(RecvTimeoutError::Disconnected) => Err("the API stopped before it served".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_line_yields_its_route_status_and_latency() {
        let line = r#"2026-12-19T00:00:00.000000Z  INFO ats_api::app: request method=GET route="/v1/business-units/{business_unit_id}/jobs/{job_id}/pipeline" status=200 latency_ms=3 latency_us=3412 trace_id="abc""#;
        assert_eq!(
            parse_request_line(line),
            Some(RequestLine {
                method: "GET".to_owned(),
                route: "/v1/business-units/{business_unit_id}/jobs/{job_id}/pipeline".to_owned(),
                status: 200,
                latency_us: 3412,
            })
        );
    }

    #[test]
    fn every_line_that_is_not_a_request_goes_to_the_log() {
        let output = "INFO serving addr=1\n\
INFO x: request method=GET route=\"/v1/a\" status=503 latency_ms=1 latency_us=1000\n\
WARN ats_api::analytics: the statement timed out\n";
        let requests = Mutex::new(Vec::new());
        let (serving, served) = mpsc::channel();
        let mut log = Vec::new();
        drain(
            output.as_bytes(),
            &requests,
            &Mutex::new(Vec::new()),
            &Mutex::new(None),
            &Mutex::new(Statements::new()),
            &serving,
            Some(&mut log),
        );
        assert_eq!(
            String::from_utf8(log).unwrap(),
            "INFO serving addr=1\nWARN ats_api::analytics: the statement timed out\n"
        );
        assert_eq!(requests.lock().unwrap().len(), 1);
        assert!(served.try_recv().is_ok());
    }

    #[test]
    fn the_slowest_statement_is_kept_and_no_statement_line_fills_the_log() {
        let output = "DEBUG analytics_statement: ran widget=\"sources\" elapsed_us=4100000\n\
DEBUG analytics_statement: ran widget=\"funnel\" elapsed_us=900\n";
        let requests = Mutex::new(Vec::new());
        let slowest = Mutex::new(None);
        let (serving, _served) = mpsc::channel();
        let mut log = Vec::new();
        drain(
            output.as_bytes(),
            &requests,
            &Mutex::new(Vec::new()),
            &slowest,
            &Mutex::new(Statements::new()),
            &serving,
            Some(&mut log),
        );
        assert_eq!(
            slowest.into_inner().unwrap(),
            Some(StatementTime {
                widget: "sources".to_owned(),
                elapsed_us: 4_100_000,
            })
        );
        assert!(log.is_empty());
    }

    #[test]
    fn a_slow_statement_warning_is_timed_and_stays_in_the_log() {
        let slow = "2026-01-01T00:00:00Z  WARN sqlx::query: slow statement: execution time \
exceeded alert threshold summary=\"SELECT a\" elapsed_secs=1.5 slow_threshold=1s";
        // A worker task runs inside a span, which the log prints between the level and the target.
        let in_task = "2026-01-01T00:00:00Z  WARN process_next_task{queue.name=\"q\" task.id=1}: \
sqlx::query: slow statement: execution time exceeded alert threshold summary=\"SELECT c\" \
elapsed_secs=2.5 slow_threshold=1s";
        let fast =
            "2026-01-01T00:00:00Z DEBUG sqlx::query: summary=\"SELECT b\" elapsed_secs=0.001";
        let statements = Mutex::new(Statements::new());
        let (serving, _served) = mpsc::channel();
        let mut log = Vec::new();
        drain(
            format!("{slow}\n{in_task}\n{fast}\n").as_bytes(),
            &Mutex::new(Vec::new()),
            &Mutex::new(Vec::new()),
            &Mutex::new(None),
            &statements,
            &serving,
            Some(&mut log),
        );
        assert_eq!(
            String::from_utf8(log).unwrap(),
            format!("{slow}\n{in_task}\n")
        );
        assert_eq!(statements.into_inner().unwrap().len(), 3);
    }

    #[test]
    fn a_query_line_yields_its_summary_and_time() {
        let line = r#"2026 DEBUG sqlx::query: summary="SELECT a, b FROM …" db.statement="\n\nSELECT a, b FROM t\n" rows_affected=0 rows_returned=1 elapsed=1.5ms elapsed_secs=0.0015"#;
        assert_eq!(parse_query_line(line), Some(("SELECT a, b FROM …", 0.0015)));
        assert_eq!(parse_query_line("2026 INFO x: serving"), None);
    }

    #[test]
    fn other_lines_are_not_requests() {
        assert_eq!(
            parse_request_line("2026 INFO ats_api::app: serving addr=127.0.0.1:1"),
            None
        );
        assert_eq!(parse_request_line("request without fields"), None);
    }
}
