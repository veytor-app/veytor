//! The built API as a child process, and the per-request lines of its log.
//!
//! The server-side latency of a request is the `latency_us` field of the `request` line the API
//! logs with the route template and the status, never a path value (`ats-api`, `log_request`). The
//! runner starts the API itself, so it reads those lines from the child's standard error.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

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

/// The API and what it logged.
pub struct ApiProcess {
    child: Child,
    pub commits: Arc<Mutex<Vec<u64>>>,
    requests: Arc<Mutex<Vec<RequestLine>>>,
    reader: Option<JoinHandle<()>>,
}

/// How the API is started.
pub struct ApiSettings<'a> {
    pub binary: &'a str,
    pub database_url: &'a str,
    pub listen_addr: &'a str,
    pub db_connections: u32,
    /// `IDENTITY_DIGEST_KEY`, base64 of at least 16 bytes: the API refuses to start without one.
    pub identity_digest_key: &'a str,
}

impl ApiProcess {
    /// Starts the API, which migrates the database, and returns once it logs that it serves.
    pub fn start(settings: &ApiSettings<'_>, ready_within: Duration) -> Result<Self, String> {
        let mut child = Command::new(settings.binary)
            .arg("serve")
            .env("DATABASE_URL", settings.database_url)
            .env("VEYTOR_LISTEN_ADDR", settings.listen_addr)
            .env(
                "VEYTOR_DB_MAX_CONNECTIONS",
                settings.db_connections.to_string(),
            )
            .env("IDENTITY_DIGEST_KEY", settings.identity_digest_key)
            .env("RUST_LOG", "info,pipeline_commit=debug")
            .env(
                "PIPELINE_CURSOR_KEY",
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
        let reader = std::thread::spawn(move || {
            let mut tail: Vec<String> = Vec::new();
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if let Some(us) = line
                    .split_whitespace()
                    .find_map(|s| s.strip_prefix("commit_started_us=")?.parse::<u64>().ok())
                {
                    timestamps.lock().expect("commit log").push(us);
                }
                if let Some(request) = parse_request_line(&line) {
                    sink.lock().expect("the log sink").push(request);
                    continue;
                }
                if line.contains("serving") {
                    let _ = serving_tx.send(());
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
        });
        let mut api = Self {
            child,
            commits,
            requests,
            reader: Some(reader),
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
    fn other_lines_are_not_requests() {
        assert_eq!(
            parse_request_line("2026 INFO ats_api::app: serving addr=127.0.0.1:1"),
            None
        );
        assert_eq!(parse_request_line("request without fields"), None);
    }
}
