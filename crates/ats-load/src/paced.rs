//! The paced mode: people at work instead of sessions without a pause. Extra information only,
//! with no budget and no verdict.
//!
//! [`PEOPLE`] people each send one request every [`EVERY`], spread evenly, so the API gets 10
//! requests a second. A request is timed from its planned start: when the answer before it is
//! late, the wait of the next one is in its time.

use std::fmt::Write as _;
use std::time::Duration;

use serde::Serialize;
use tokio::time::Instant;

use crate::cpu::CpuTime;
use crate::report::{Tally, millis};
use crate::stats::percentile;

pub const PEOPLE: usize = 50;
pub const EVERY: Duration = Duration::from_secs(5);

/// When, after the start of the pass, `person` sends the request of their `turn`.
pub fn planned(person: usize, turn: u64) -> Duration {
    let turns = u32::try_from(turn).unwrap_or(u32::MAX);
    EVERY * turns + EVERY * person as u32 / PEOPLE as u32
}

/// Waits for the planned start of a request and returns it, also when it is already past.
pub async fn wait(start: Instant, person: usize, turn: u64) -> Instant {
    let at = start + planned(person, turn);
    tokio::time::sleep_until(at).await;
    at
}

/// One operation under the paced load.
#[derive(Debug, Clone, Serialize)]
pub struct Paced {
    pub operation: String,
    pub requests: u64,
    pub errors: u64,
    pub p50_us: Option<u64>,
    pub p95_us: Option<u64>,
    /// The CPU of each process over the whole pass.
    pub cpu: Vec<CpuTime>,
    /// The pass's error descriptions that are about this operation.
    pub error_samples: Vec<String>,
}

/// One row per operation the pass sent, from what the people saw.
pub fn results(tally: &Tally, cpu: &[CpuTime]) -> Vec<Paced> {
    tally
        .requests
        .iter()
        .map(|(&operation, &requests)| {
            let mut times = tally.planned_us.get(operation).cloned().unwrap_or_default();
            times.sort_unstable();
            Paced {
                operation: operation.to_owned(),
                requests,
                errors: tally.errors.get(operation).copied().unwrap_or(0),
                p50_us: percentile(&times, 50),
                p95_us: percentile(&times, 95),
                cpu: cpu.to_vec(),
                error_samples: tally
                    .samples
                    .iter()
                    .filter(|sample| sample.starts_with(&format!("{operation}:")))
                    .cloned()
                    .collect(),
            }
        })
        .collect()
}

/// The Markdown table; empty when there is no paced pass.
pub fn markdown(rows: &[Paced]) -> String {
    let mut out = String::new();
    if rows.is_empty() {
        return out;
    }
    out.push_str(
        "\n### Paced load (extra information, no pass or fail)\n\n\
         50 people, one request each every 5 seconds. Times run from the planned start of a \
         request. The CPU share is that of the whole pass.\n\n\
         | Operation | Requests | Errors | p50 ms | p95 ms | API CPU % | PostgreSQL CPU % | \
         ats-load CPU % |\n\
         | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n",
    );
    let time = |value: Option<u64>| value.map_or_else(|| "n/a".to_owned(), millis);
    for row in rows {
        let share = |process: &str| {
            row.cpu
                .iter()
                .find(|cpu| cpu.process == process)
                .and_then(|cpu| cpu.share_percent)
                .map_or_else(|| "n/a".to_owned(), |share| format!("{share:.1}"))
        };
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} | {} | {} |",
            row.operation,
            row.requests,
            row.errors,
            time(row.p50_us),
            time(row.p95_us),
            share("API"),
            share("PostgreSQL"),
            share("ats-load"),
        );
    }
    for sample in rows.iter().flat_map(|row| &row.error_samples) {
        let _ = writeln!(out, "- error sample: {sample}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_people_together_send_ten_requests_a_second() {
        let offsets: Vec<u128> = (0..2)
            .flat_map(|turn| (0..PEOPLE).map(move |person| planned(person, turn).as_millis()))
            .collect();
        let expected: Vec<u128> = (0..100).map(|n| n * 100).collect();
        assert_eq!(offsets, expected);
    }

    #[tokio::test(start_paused = true)]
    async fn a_late_request_is_timed_from_its_planned_start() {
        let start = Instant::now();
        // The answer before this one took 12 s, so the turn planned at 5 s is 7 s late.
        tokio::time::advance(Duration::from_secs(12)).await;
        let planned_start = wait(start, 0, 1).await;
        assert_eq!(planned_start.elapsed(), Duration::from_secs(7));
        // A turn that is not due yet is waited for.
        let planned_start = wait(start, 0, 3).await;
        assert_eq!(planned_start, start + EVERY * 3);
        assert!(planned_start.elapsed() < Duration::from_millis(5));
    }

    #[test]
    fn each_operation_gets_its_percentiles_its_errors_and_the_cpu_of_the_pass() {
        let mut tally = Tally::default();
        tally.requests.insert("board_load", 3);
        tally.errors.insert("board_load", 1);
        tally.planned_us.insert("board_load", vec![3_000, 1_000]);
        tally.samples.push("board_load: status 503".to_owned());
        let cpu = [CpuTime {
            process: "API",
            seconds: Some(1.0),
            share_percent: Some(12.34),
        }];
        let rows = results(&tally, &cpu);
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].requests, rows[0].errors), (3, 1));
        assert_eq!((rows[0].p50_us, rows[0].p95_us), (Some(1_000), Some(3_000)));
        let table = markdown(&rows);
        assert!(
            table.contains("| board_load | 3 | 1 | 1.000 | 3.000 | 12.3 |"),
            "{table}"
        );
        assert!(
            table.contains("- error sample: board_load: status 503"),
            "{table}"
        );
        assert_eq!(markdown(&[]), "");
    }
}
