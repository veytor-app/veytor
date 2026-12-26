//! Where the time of a phase goes: CPU per request, what the database backends wait for, and
//! the time of each statement.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection};
use tokio::task::JoinHandle;

use crate::cpu::CpuTime;

/// How often the backends are looked at. A busy machine looks less often, so a sample is
/// weighed by the time the phase took over the number of looks.
const SAMPLE_EVERY: Duration = Duration::from_millis(20);
/// The statements and waits a phase lists.
const LISTED: usize = 6;

/// The statements of one phase, by their first words: how often, and for how long in all.
pub type Statements = BTreeMap<String, (u64, f64)>;

/// The busy backends of the database at one look: the class of the wait, the wait, and the
/// start of the statement. Statements hold placeholders, never values.
const BUSY: &str = "\
SELECT CASE WHEN state <> 'active' THEN 'IdleInTransaction'
            ELSE coalesce(wait_event_type, 'Running') END,
       coalesce(wait_event, ''),
       left(btrim(regexp_replace(query, '\\s+', ' ', 'g')), 70)
FROM pg_stat_activity
WHERE datname = current_database() AND pid <> pg_backend_pid()
  AND state IN ('active', 'idle in transaction')";

/// What the looks of one phase saw.
#[derive(Debug, Default, Clone)]
pub struct Waits {
    looks: u64,
    classes: BTreeMap<String, u64>,
    details: BTreeMap<String, u64>,
}

impl Waits {
    /// Adds one look.
    pub fn add(&mut self, backends: &[(String, String, String)]) {
        self.looks += 1;
        for (class, event, statement) in backends {
            *self.classes.entry(class.clone()).or_default() += 1;
            *self
                .details
                .entry(format!("{class} {event}: {statement}"))
                .or_default() += 1;
        }
    }

    /// The backend time each request spent in each class and on the commonest waits, in
    /// milliseconds, over a phase of `elapsed` that served `requests`.
    pub fn per_request(&self, elapsed: Duration, requests: u64) -> (Shares, Shares) {
        if self.looks == 0 || requests == 0 {
            return (Vec::new(), Vec::new());
        }
        let each = elapsed.as_secs_f64() * 1000.0 / self.looks as f64 / requests as f64;
        let shares = |counts: &BTreeMap<String, u64>| {
            let mut shares: Shares = counts
                .iter()
                .map(|(name, count)| (name.clone(), *count as f64 * each))
                .collect();
            shares.sort_by(|a, b| b.1.total_cmp(&a.1));
            shares
        };
        let mut details = shares(&self.details);
        details.truncate(LISTED);
        (shares(&self.classes), details)
    }
}

/// Names and milliseconds per request, the largest first.
pub type Shares = Vec<(String, f64)>;

/// Looks at the backends until it is stopped.
pub struct Sampler {
    stop: Arc<AtomicBool>,
    task: JoinHandle<Result<Waits, sqlx::Error>>,
    started: Instant,
}

impl Sampler {
    pub async fn start(options: &PgConnectOptions) -> Result<Self, String> {
        let mut connection = PgConnection::connect_with(options)
            .await
            .map_err(|error| format!("cannot connect the sampler: {error}"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let task = tokio::spawn(async move {
            let mut waits = Waits::default();
            let mut ticks = tokio::time::interval(SAMPLE_EVERY);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            while !stopped.load(Ordering::Acquire) {
                ticks.tick().await;
                let backends: Vec<(String, String, String)> =
                    sqlx::query_as(BUSY).fetch_all(&mut connection).await?;
                waits.add(&backends);
            }
            Ok(waits)
        });
        Ok(Self {
            stop,
            task,
            started: Instant::now(),
        })
    }

    /// What was seen, and for how long the sampler looked.
    pub async fn stop(self) -> Result<(Waits, Duration), String> {
        let elapsed = self.started.elapsed();
        self.stop.store(true, Ordering::Release);
        let waits = self
            .task
            .await
            .map_err(|error| format!("the sampler panicked: {error}"))?
            .map_err(|error| format!("the sampler failed: {error}"))?;
        Ok((waits, elapsed))
    }
}

/// What one pass of one operation used, per request.
#[derive(Debug, Clone, Serialize)]
pub struct Probe {
    pub operation: String,
    pub pass: &'static str,
    pub sessions: usize,
    pub requests: u64,
    pub p50_us: Option<u64>,
    pub p95_us: Option<u64>,
    pub api_cpu_ms: Option<f64>,
    pub postgres_cpu_ms: Option<f64>,
    pub load_cpu_ms: Option<f64>,
    /// The share of all CPUs that the three processes used together.
    pub cpu_share_percent: f64,
    /// Backend time by class of wait.
    pub backend_ms: Shares,
    pub top_waits: Shares,
    /// Only for the passes that log statements: (first words, runs per request, ms per request).
    pub statements: Vec<(String, f64, f64)>,
}

impl Probe {
    /// Fills the CPU columns from the times the processes used over the pass.
    pub fn set_cpu(&mut self, used: &[CpuTime]) {
        let per_request = |name: &str| {
            used.iter()
                .find(|cpu| cpu.process == name)
                .and_then(|cpu| cpu.seconds)
                .map(|seconds| seconds * 1000.0 / self.requests.max(1) as f64)
        };
        self.api_cpu_ms = per_request("API");
        self.postgres_cpu_ms = per_request("PostgreSQL");
        self.load_cpu_ms = per_request("ats-load");
        self.cpu_share_percent = used.iter().filter_map(|cpu| cpu.share_percent).sum();
    }

    /// The statements that took longest, per request.
    pub fn set_statements(&mut self, statements: &Statements) {
        let requests = self.requests.max(1) as f64;
        let mut listed: Vec<(String, f64, f64)> = statements
            .iter()
            .map(|(summary, (runs, secs))| {
                (
                    summary.clone(),
                    *runs as f64 / requests,
                    secs * 1000.0 / requests,
                )
            })
            .collect();
        listed.sort_by(|a, b| b.2.total_cmp(&a.2));
        let total = listed.iter().map(|s| s.2).sum();
        let runs = listed.iter().map(|s| s.1).sum();
        listed.truncate(LISTED);
        if !listed.is_empty() {
            listed.insert(0, ("all statements".to_owned(), runs, total));
        }
        self.statements = listed;
    }

    fn backend(&self, class: &str) -> f64 {
        self.backend_ms
            .iter()
            .find(|(name, _)| name == class)
            .map_or(0.0, |(_, ms)| *ms)
    }
}

/// The Markdown tables of the probes; empty when there are none.
pub fn markdown(probes: &[Probe]) -> String {
    let mut out = String::new();
    if probes.is_empty() {
        return out;
    }
    let ms = |value: Option<f64>| value.map_or_else(|| "n/a".to_owned(), |v| format!("{v:.1}"));
    let latency =
        |value: Option<u64>| value.map_or_else(|| "n/a".to_owned(), crate::report::millis);
    out.push_str(
        "\n### Where the time goes, per request\n\n\
         | Operation | Pass | Requests | p50 ms | p95 ms | API CPU ms | PostgreSQL CPU ms | \
         ats-load CPU ms | CPUs used % | Backend running ms | Lock ms | LWLock ms | IO ms | \
         Idle in transaction ms | All statements ms |\n\
         | :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | \
         ---: | ---: | ---: |\n",
    );
    for probe in probes {
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} | {} | {} | {:.0} | {:.1} | {:.1} | {:.1} | {:.1} | \
             {:.1} | {} |",
            probe.operation,
            probe.pass,
            probe.requests,
            latency(probe.p50_us),
            latency(probe.p95_us),
            ms(probe.api_cpu_ms),
            ms(probe.postgres_cpu_ms),
            ms(probe.load_cpu_ms),
            probe.cpu_share_percent,
            probe.backend("Running"),
            probe.backend("Lock"),
            probe.backend("LWLock"),
            probe.backend("IO"),
            probe.backend("IdleInTransaction"),
            ms(probe.statements.first().map(|s| s.2)),
        );
    }
    for probe in probes {
        let _ = writeln!(out, "\n**{}, {}**", probe.operation, probe.pass);
        for (name, ms) in &probe.top_waits {
            let _ = writeln!(out, "- backend {ms:.2} ms: `{name}`");
        }
        for (summary, runs, ms) in &probe.statements {
            let _ = writeln!(out, "- statement {ms:.2} ms in {runs:.1} runs: `{summary}`");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn backend(class: &str) -> (String, String, String) {
        (class.to_owned(), "e".to_owned(), "SELECT 1".to_owned())
    }

    #[test]
    fn a_look_is_weighed_by_the_time_between_looks_and_shared_over_the_requests() {
        let mut waits = Waits::default();
        waits.add(&[backend("Lock"), backend("Lock"), backend("Running")]);
        waits.add(&[backend("Lock")]);
        // Two looks over 100 ms are 50 ms each; 10 requests.
        let (classes, details) = waits.per_request(Duration::from_millis(100), 10);
        assert_eq!(
            classes,
            [("Lock".to_owned(), 15.0), ("Running".to_owned(), 5.0)]
        );
        assert_eq!(details[0], ("Lock e: SELECT 1".to_owned(), 15.0));
        assert_eq!(
            Waits::default().per_request(Duration::from_secs(1), 1),
            (Vec::new(), Vec::new())
        );
    }

    #[test]
    fn statements_are_listed_per_request_under_their_total() {
        let mut probe = Probe {
            operation: "op".to_owned(),
            pass: "one session",
            sessions: 1,
            requests: 10,
            p50_us: None,
            p95_us: None,
            api_cpu_ms: None,
            postgres_cpu_ms: None,
            load_cpu_ms: None,
            cpu_share_percent: 0.0,
            backend_ms: Vec::new(),
            top_waits: Vec::new(),
            statements: Vec::new(),
        };
        probe.set_statements(&Statements::from([
            ("SELECT a".to_owned(), (10, 0.5)),
            ("SELECT b".to_owned(), (20, 1.5)),
        ]));
        assert_eq!(
            probe.statements,
            [
                ("all statements".to_owned(), 3.0, 200.0),
                ("SELECT b".to_owned(), 2.0, 150.0),
                ("SELECT a".to_owned(), 1.0, 50.0),
            ]
        );
        assert!(markdown(&[probe]).contains("| op | one session | 10 |"));
    }
}
