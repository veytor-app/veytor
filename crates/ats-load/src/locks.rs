//! Who holds the lock a backend waits for: each waiting backend and the backends that block it
//! (`pg_blocking_pids`), looked at while a pass runs.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::Serialize;
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection};
use tokio::task::JoinHandle;

const SAMPLE_EVERY: Duration = Duration::from_millis(20);
const LISTED: usize = 12;

/// One waiter and one of its blockers at one look. Statements hold placeholders, never values.
const BLOCKED: &str = "\
SELECT regexp_replace(btrim(regexp_replace(w.query, '\\s+', ' ', 'g')),
                      '^(.{70}).{20,}(.{40})$', '\\1 … \\2') AS waiter,
       coalesce((SELECT string_agg(DISTINCT l.relation::regclass::text, ',') FROM pg_locks l
                 WHERE l.pid = w.pid AND l.locktype = 'tuple'), '') AS row_of,
       regexp_replace(btrim(regexp_replace(b.query, '\\s+', ' ', 'g')),
                      '^(.{70}).{20,}(.{40})$', '\\1 … \\2') AS holder,
       b.state AS holder_state,
       CASE WHEN b.state <> 'active' THEN ''
            ELSE coalesce(b.wait_event_type || ' ' || b.wait_event, 'Running') END AS holder_wait,
       coalesce(b.wait_event_type = 'Lock' AND b.state = 'active', false) AS holder_blocked,
       coalesce(extract(epoch FROM clock_timestamp() - b.xact_start) * 1000, 0)::float8 AS holder_xact_ms,
       coalesce(extract(epoch FROM clock_timestamp() - w.query_start) * 1000, 0)::float8 AS waited_ms
FROM pg_stat_activity w
CROSS JOIN LATERAL unnest(pg_blocking_pids(w.pid)) AS p(pid)
JOIN pg_stat_activity b ON b.pid = p.pid
WHERE w.datname = current_database() AND w.wait_event_type = 'Lock'";

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Look {
    pub waiter: String,
    pub row_of: String,
    pub holder: String,
    pub holder_state: String,
    pub holder_wait: String,
    /// The blocker waits for a lock itself, so it is not the head of the chain.
    pub holder_blocked: bool,
    pub holder_xact_ms: f64,
    pub waited_ms: f64,
}

/// What all looks saw of one waiting statement behind one blocking statement.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Edge {
    pub waiter: String,
    pub row_of: String,
    pub holder: String,
    pub holder_state: String,
    pub holder_wait: String,
    pub holder_blocked: bool,
    pub seen: u64,
    pub longest_wait_ms: f64,
    pub oldest_holder_xact_ms: f64,
}

type Key = (String, String, String, String, String, bool);

#[derive(Debug, Default)]
pub struct Chains(BTreeMap<Key, (u64, f64, f64)>);

impl Chains {
    pub fn add(&mut self, looks: Vec<Look>) {
        for look in looks {
            let key = (
                look.waiter,
                look.row_of,
                look.holder,
                look.holder_state,
                look.holder_wait,
                look.holder_blocked,
            );
            let (seen, waited, age) = self.0.entry(key).or_default();
            *seen += 1;
            *waited = waited.max(look.waited_ms);
            *age = age.max(look.holder_xact_ms);
        }
    }

    /// The heads of chains first (their holder waits for no lock), each group by longest wait.
    pub fn edges(self) -> Vec<Edge> {
        let mut edges: Vec<Edge> = self
            .0
            .into_iter()
            .map(|(key, (seen, longest_wait_ms, oldest_holder_xact_ms))| {
                let (waiter, row_of, holder, holder_state, holder_wait, holder_blocked) = key;
                Edge {
                    waiter,
                    row_of,
                    holder,
                    holder_state,
                    holder_wait,
                    holder_blocked,
                    seen,
                    longest_wait_ms,
                    oldest_holder_xact_ms,
                }
            })
            .collect();
        edges.sort_by(|a, b| {
            a.holder_blocked
                .cmp(&b.holder_blocked)
                .then(b.longest_wait_ms.total_cmp(&a.longest_wait_ms))
        });
        edges
    }
}

/// Looks at the blocked backends until it is stopped.
pub struct Sampler {
    stop: Arc<AtomicBool>,
    task: JoinHandle<Result<Chains, sqlx::Error>>,
}

impl Sampler {
    pub async fn start(options: &PgConnectOptions) -> Result<Self, String> {
        let mut connection = PgConnection::connect_with(options)
            .await
            .map_err(|error| format!("cannot connect the lock sampler: {error}"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let task = tokio::spawn(async move {
            let mut chains = Chains::default();
            let mut ticks = tokio::time::interval(SAMPLE_EVERY);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            while !stopped.load(Ordering::Acquire) {
                ticks.tick().await;
                chains.add(sqlx::query_as(BLOCKED).fetch_all(&mut connection).await?);
            }
            Ok(chains)
        });
        Ok(Self { stop, task })
    }

    pub async fn stop(self) -> Result<Vec<Edge>, String> {
        self.stop.store(true, Ordering::Release);
        let chains = self
            .task
            .await
            .map_err(|error| format!("the lock sampler panicked: {error}"))?
            .map_err(|error| format!("the lock sampler failed: {error}"))?;
        Ok(chains.edges())
    }
}

/// The Markdown table of the longest waits; empty when nothing was seen to wait.
pub fn markdown(edges: &[Edge]) -> String {
    let mut out = String::new();
    if edges.is_empty() {
        return out;
    }
    out.push_str(
        "\n### Lock waits of the paced save\n\n\
         Heads of chains first. A holder that waits for a lock itself is not a head.\n\n\
         | Waiter | Row of | Holder | Holder state | Holder is blocked | Looks | \
         Longest wait ms | Oldest holder transaction ms |\n\
         | :--- | :--- | :--- | :--- | :--- | ---: | ---: | ---: |\n",
    );
    let heads = edges.iter().filter(|e| !e.holder_blocked).take(LISTED);
    let others = edges.iter().filter(|e| e.holder_blocked).take(LISTED);
    for edge in heads.chain(others) {
        let _ = writeln!(
            out,
            "| `{}` | {} | `{}` | {} {} | {} | {} | {:.0} | {:.0} |",
            edge.waiter,
            edge.row_of,
            edge.holder,
            edge.holder_state,
            edge.holder_wait,
            if edge.holder_blocked { "yes" } else { "no" },
            edge.seen,
            edge.longest_wait_ms,
            edge.oldest_holder_xact_ms,
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look(holder: &str, blocked: bool, waited_ms: f64, age: f64) -> Look {
        Look {
            waiter: "w".to_owned(),
            row_of: "jobs".to_owned(),
            holder: holder.to_owned(),
            holder_state: "active".to_owned(),
            holder_wait: "Running".to_owned(),
            holder_blocked: blocked,
            holder_xact_ms: age,
            waited_ms,
        }
    }

    #[test]
    fn looks_are_merged_and_the_heads_of_chains_come_first() {
        let mut chains = Chains::default();
        chains.add(vec![
            look("queued", true, 900.0, 950.0),
            look("head", false, 20.0, 40.0),
        ]);
        chains.add(vec![look("head", false, 40.0, 30.0)]);
        let edges = chains.edges();
        assert_eq!(edges[0].holder, "head");
        assert_eq!(
            (
                edges[0].seen,
                edges[0].longest_wait_ms,
                edges[0].oldest_holder_xact_ms
            ),
            (2, 40.0, 40.0)
        );
        assert_eq!(edges[1].holder, "queued");
        assert!(markdown(&edges).contains("| jobs | `head` |"));
        assert_eq!(markdown(&[]), "");
    }
}
