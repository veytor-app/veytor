//! Runs a Veytor binary (`ats-api` or the Enterprise binary) for the parity scenario: its
//! `bootstrap` command, and its `serve` command on a loopback port, with a loopback stand-in for
//! the email provider so the scenario can read invitation links.
//!
//! Nothing here sleeps: the server is ready when it logs the address it serves on, and the
//! email stand-in records each message before it answers, so a message is there as soon as the
//! request that sends it returns.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::routing::post;
use serde_json::{Value, json};

/// The page-token key of the parity server, so that a scenario can open a session's link.
pub const SCREENING_PAGE_TOKEN_KEY: &str = "cGFyaXR5LXNjcmVlbmluZy1wYWdlLWtleS0wMDAwMDE=";

/// The public origin the server is configured with, sent as `Origin`.
pub const ORIGIN: &str = "https://ats.veytor.test";

/// How long the server may take to migrate the database and start serving.
const STARTUP: Duration = Duration::from_secs(120);

/// One binary and the database it runs against.
#[derive(Debug, Clone)]
pub struct Binary {
    pub path: PathBuf,
    pub database_url: String,
    /// `VEYTOR_LICENSE_KEY` of the server, when the run configures one.
    pub license_key: Option<String>,
}

impl Binary {
    fn command(&self, email_api: Option<&str>) -> Command {
        let mut command = Command::new(&self.path);
        command
            .env_clear()
            .env("DATABASE_URL", &self.database_url)
            .env("VEYTOR_LISTEN_ADDR", "127.0.0.1:0")
            .env("PUBLIC_ORIGIN", ORIGIN)
            .env(
                "PIPELINE_CURSOR_KEY",
                "ERERERERERERERERERERERERERERERERERERERERERE",
            )
            .env(
                "SPAM_NETWORK_KEY",
                "dmV5dG9yLXRlc3Qtc3BhbS1uZXR3b3JrLWtleS0zMmI=",
            )
            .env(
                "SCHEDULING_LINK_KEY",
                "REREREREREREREREREREREREREREREREREREREREREQ",
            )
            .env(
                "ASSESSMENT_LINK_KEY",
                "VVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVU",
            )
            .env(
                "OFFER_LINK_KEY",
                "IiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiI",
            )
            .env(
                "TALENT_SEARCH_CURSOR_KEY",
                "MzMzMzMzMzMzMzMzMzMzMzMzMzMzMzMzMzMzMzMzMzM",
            )
            // 32 bytes, base64: the key of ADR 0010 section 2, the same for both editions.
            .env(
                "IDENTITY_DIGEST_KEY",
                "dGFsdm9yby10ZXN0LWlkZW50aXR5LWRpZ2VzdC1rZXk=",
            )
            // Encrypts the webhook signing secrets.
            .env(
                "SECRETS_ENCRYPTION_KEYS",
                "1:dGFsdm9yby10ZXN0LWlkZW50aXR5LWRpZ2VzdC1rZXk=",
            )
            .env("RUST_LOG", "info")
            .env("NO_COLOR", "1");
        if let Some(base_url) = email_api {
            command
                .env("EMAIL_BACKEND", "resend")
                .env("EMAIL_FROM", "Veytor <no-reply@veytor.test>")
                .env("RESEND_API_KEY", "parity-test-key")
                .env("RESEND_BASE_URL", base_url);
        }
        if let Some(keys) = &self.license_key {
            command.env("VEYTOR_LICENSE_KEY", keys);
        }
        if let Some(path) = std::env::var_os("PATH") {
            command.env("PATH", path);
        }
        command
    }

    /// Runs `bootstrap` with `args`, the password on standard input.
    pub fn bootstrap(&self, args: &[&str], password: &str) -> Output {
        let mut child = self
            .command(None)
            .arg("bootstrap")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|err| panic!("run {} bootstrap: {err}", self.path.display()));
        child
            .stdin
            .take()
            .expect("piped standard input")
            .write_all(format!("{password}\n").as_bytes())
            .expect("write the password");
        child.wait_with_output().expect("wait for bootstrap")
    }

    /// Starts `serve`, sending email to `email_api`, and waits until it serves.
    pub fn serve(&self, email_api: &str, graph_api: &str) -> Server {
        let mut child = self
            .command(Some(email_api))
            // Screening over the WhatsApp stand-in.
            .env("WHATSAPP_GRAPH_BASE_URL", graph_api)
            .env(
                "SCREENING_HASH_KEY",
                "cGFyaXR5LXNjcmVlbmluZy1oYXNoLWtleS0wMDAwMDE=",
            )
            .env("SCREENING_PAGE_TOKEN_KEY", SCREENING_PAGE_TOKEN_KEY)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|err| panic!("run {} serve: {err}", self.path.display()));
        // Drains the log for the life of the process, so the server never blocks on a full pipe.
        let stderr = child.stderr.take().expect("piped standard error");
        let (lines, received) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                let Ok(line) = line else { break };
                if lines.send(line).is_err() {
                    break;
                }
            }
        });
        let mut server = Server {
            child,
            base_url: String::new(),
            log: Mutex::new(received),
        };
        let deadline = Instant::now() + STARTUP;
        let mut log = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = server.log.lock().expect("lock").recv_timeout(left);
            match line {
                Ok(line) => {
                    if let Some(addr) = serving_addr(&line) {
                        server.base_url = format!("http://{addr}");
                        return server;
                    }
                    log.push(line);
                }
                Err(_) => panic!(
                    "{} did not start serving within {STARTUP:?}:\n{}",
                    self.path.display(),
                    log.join("\n")
                ),
            }
        }
    }
}

/// The address in the server's `serving` log line (`... serving addr=127.0.0.1:41234`).
fn serving_addr(line: &str) -> Option<&str> {
    if !line.contains("serving") {
        return None;
    }
    let start = line.find("addr=")? + "addr=".len();
    let rest = &line[start..];
    Some(rest.split_whitespace().next().unwrap_or(rest))
}

/// A running `serve`. Dropping it stops the process.
#[derive(Debug)]
pub struct Server {
    child: Child,
    pub base_url: String,
    log: Mutex<mpsc::Receiver<String>>,
}

impl Server {
    /// The log lines written since the last call, for a failure message.
    pub fn recent_log(&self) -> String {
        let log = self.log.lock().expect("lock");
        log.try_iter().collect::<Vec<_>>().join("\n")
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A loopback stand-in for the Resend API: it records every message and accepts it.
#[derive(Debug, Clone)]
pub struct EmailApi {
    pub base_url: String,
    sent: Arc<Mutex<Vec<Value>>>,
}

impl EmailApi {
    pub async fn start() -> Self {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .route("/emails", post(record))
            .with_state(sent.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the email stand-in");
        let addr = listener.local_addr().expect("its address");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            base_url: format!("http://{addr}"),
            sent,
        }
    }

    /// Every message received, oldest first, as the provider's JSON request.
    pub fn sent(&self) -> Vec<Value> {
        self.sent.lock().expect("lock").clone()
    }
}

async fn record(
    State(sent): State<Arc<Mutex<Vec<Value>>>>,
    Json(email): Json<Value>,
) -> Json<Value> {
    sent.lock().expect("lock").push(email);
    Json(json!({ "id": "parity-message" }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_is_read_from_the_serving_line() {
        assert_eq!(
            serving_addr("2026-12-01T10:00:00Z  INFO ats_api::app: serving addr=127.0.0.1:41234"),
            Some("127.0.0.1:41234")
        );
        assert_eq!(serving_addr("INFO migrations are up to date"), None);
    }
}
