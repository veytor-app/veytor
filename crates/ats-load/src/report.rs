//! The verdict of a run: percentiles per operation against the budgets, and the report the
//! workflow uploads.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::Serialize;

use crate::api::RequestLine;
use crate::budgets::Budgets;
use crate::cpu::CpuTime;
use crate::stats::percentile;

/// An operation of a scenario, and the route the API logs it under.
#[derive(Debug, Clone, Copy)]
pub struct OperationSpec {
    pub name: &'static str,
    pub method: &'static str,
    pub route: &'static str,
}

/// What the sessions saw on the client side.
#[derive(Debug, Default, Clone)]
pub struct Tally {
    /// Requests sent, by operation.
    pub requests: BTreeMap<&'static str, u64>,
    /// Responses that were not the expected `2xx`, timeouts, and connection errors, by operation.
    pub errors: BTreeMap<&'static str, u64>,
    /// A few distinct error descriptions, for the report. Never a URL or a body.
    pub samples: Vec<String>,
    /// The paced mode only: each answered request, from its planned start.
    pub planned_us: BTreeMap<&'static str, Vec<u64>>,
}

impl Tally {
    pub fn merge(&mut self, other: Tally) {
        for (name, count) in other.requests {
            *self.requests.entry(name).or_default() += count;
        }
        for (name, count) in other.errors {
            *self.errors.entry(name).or_default() += count;
        }
        for (name, times) in other.planned_us {
            self.planned_us.entry(name).or_default().extend(times);
        }
        for sample in other.samples {
            if self.samples.len() < 10 && !self.samples.contains(&sample) {
                self.samples.push(sample);
            }
        }
    }
}

/// The result of one operation.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct OperationResult {
    pub operation: String,
    pub requests: u64,
    pub errors: u64,
    pub p50_us: Option<u64>,
    pub p95_us: Option<u64>,
    pub p99_us: Option<u64>,
    pub budget_p95_us: Option<u64>,
    pub within_budget: bool,
}

/// A count of the board that is still an index-only scan, read from its plan after the run.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct HeapFetches {
    /// Which count.
    pub count: &'static str,
    pub rows_counted: u64,
    pub heap_fetches: u64,
}

/// The re-score children of one save the workers finished once its fan-out was over, on a queue
/// that held no others. Reported, not judged.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SettleRate {
    /// Children finished per second, one figure for each window of one minute.
    pub rates: Vec<f64>,
    /// The same over all windows together.
    pub mean: f64,
    pub pending_start: i64,
    pub pending_end: i64,
}

/// The settle rate, or why a run that looked for it has none.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(untagged)]
pub enum SettleOutcome {
    Measured(SettleRate),
    NotMeasured { not_measured: String },
}

/// Where the numbers were measured: a latency means nothing without its machine.
#[derive(Debug, Clone, Serialize)]
pub struct Runner {
    pub name: String,
    pub os: &'static str,
    pub arch: &'static str,
    pub cpus: usize,
}

impl Runner {
    pub fn detect() -> Self {
        Self {
            name: std::env::var("ATS_LOAD_RUNNER").unwrap_or_else(|_| "unnamed runner".to_owned()),
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            cpus: std::thread::available_parallelism().map_or(1, usize::from),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub scenario: String,
    pub runner: Runner,
    pub seed: u64,
    pub sessions: usize,
    pub operations: u64,
    pub elapsed_secs: f64,
    /// The queues of the daily jobs that the run held, so it measured none of them.
    pub held_daily_jobs: Vec<&'static str>,
    pub results: Vec<OperationResult>,
    pub heap_fetches: Vec<HeapFetches>,
    /// `match-ranking` only, and not of a run of one operation or whose fan-out did not finish.
    pub settle_rate: Option<SettleOutcome>,
    pub cpu: Vec<CpuTime>,
    pub slowest_statement: Option<SlowestStatement>,
    /// Where the time of each operation goes, when the scenario measures it.
    pub probes: Vec<crate::probe::Probe>,
    /// Who held the locks the paced save of `match-ranking` waited for.
    pub blocking: Vec<crate::locks::Edge>,
    /// The paced pass as the people saw it, from the planned start of a request. Not judged.
    pub paced: Vec<crate::paced::Paced>,
    /// The pass without a pause. Its latencies are not judged.
    pub without_pause: Vec<OperationResult>,
    pub failures: Vec<String>,
    pub passed: bool,
}

/// The slowest analytics statement of the run under load, and the timeout it ran under. It is
/// reported, not judged: the margin between the two is the reader's to weigh.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SlowestStatement {
    pub widget: String,
    pub ms: f64,
    pub limit_ms: f64,
}

fn slowest_line(slowest: Option<&SlowestStatement>) -> String {
    slowest.map_or_else(String::new, |slowest| {
        format!(
            "\nSlowest analytics statement under load: {:.3} ms (`{}`), statement timeout {:.3} ms.\n",
            slowest.ms, slowest.widget, slowest.limit_ms
        )
    })
}

/// Compares the server's log with the budgets. A budget with no operation, an operation with no
/// budget, a p95 over its budget, an error, or a log that does not hold every request fails the
/// run. The budgets judge the paced pass (people at work).
pub fn evaluate(
    specs: &[OperationSpec],
    budgets: &Budgets,
    requests: &[RequestLine],
    tally: &Tally,
) -> (Vec<OperationResult>, Vec<String>) {
    results_of(specs, budgets, requests, tally, true)
}

/// The same results for the pass without a pause, whose latencies are not judged: an error or a
/// log that does not hold every request still fails the run.
pub fn evaluate_unjudged(
    specs: &[OperationSpec],
    budgets: &Budgets,
    requests: &[RequestLine],
    tally: &Tally,
) -> (Vec<OperationResult>, Vec<String>) {
    results_of(specs, budgets, requests, tally, false)
}

fn results_of(
    specs: &[OperationSpec],
    budgets: &Budgets,
    requests: &[RequestLine],
    tally: &Tally,
    judged: bool,
) -> (Vec<OperationResult>, Vec<String>) {
    let mut failures = Vec::new();
    for name in budgets.p95_ms.keys() {
        if !specs.iter().any(|spec| spec.name == name) {
            failures.push(format!(
                "the budgets file names {name}, which the scenario does not run"
            ));
        }
    }
    let mut results = Vec::new();
    for spec in specs {
        let lines: Vec<&RequestLine> = requests
            .iter()
            .filter(|line| line.method == spec.method && line.route == spec.route)
            .collect();
        let mut latencies: Vec<u64> = lines
            .iter()
            .filter(|line| (200..300).contains(&line.status))
            .map(|line| line.latency_us)
            .collect();
        latencies.sort_unstable();
        let sent = tally.requests.get(spec.name).copied().unwrap_or(0);
        let server_errors = lines.len() - latencies.len();
        let errors = tally
            .errors
            .get(spec.name)
            .copied()
            .unwrap_or(0)
            .max(server_errors as u64);
        let budget = budgets.p95_micros(spec.name);
        let p95 = percentile(&latencies, 95);
        if budget.is_none() {
            failures.push(format!("{} has no budget in the budgets file", spec.name));
        }
        if sent == 0 {
            failures.push(format!("{} never ran", spec.name));
        }
        if (lines.len() as u64) < sent.saturating_sub(errors) {
            failures.push(format!(
                "the API logged {} {} requests; the sessions sent {sent}",
                lines.len(),
                spec.name
            ));
        }
        if errors > 0 {
            failures.push(format!("{} had {errors} errors", spec.name));
        }
        let within_budget = match (p95, budget) {
            (Some(p95), Some(budget)) => p95 <= budget,
            _ => false,
        };
        if judged && !within_budget && budget.is_some() && p95.is_some() {
            failures.push(format!(
                "{} p95 {} ms is over its budget of {} ms",
                spec.name,
                millis(p95.unwrap_or(0)),
                millis(budget.unwrap_or(0))
            ));
        }
        results.push(OperationResult {
            operation: spec.name.to_owned(),
            requests: sent,
            errors,
            p50_us: percentile(&latencies, 50),
            p95_us: p95,
            p99_us: percentile(&latencies, 99),
            budget_p95_us: budget,
            within_budget,
        });
    }
    (results, failures)
}

/// One row per operation: the server-side latencies and the budget.
fn table(out: &mut String, results: &[OperationResult]) {
    let _ = writeln!(
        out,
        "| Operation | Requests | Errors | p50 ms | p95 ms | p99 ms | p95 budget ms |"
    );
    let _ = writeln!(out, "| :--- | ---: | ---: | ---: | ---: | ---: | ---: |");
    let cell = |value: Option<u64>| value.map_or_else(|| "n/a".to_owned(), millis);
    for result in results {
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} | {} |",
            result.operation,
            result.requests,
            result.errors,
            cell(result.p50_us),
            cell(result.p95_us),
            cell(result.p99_us),
            cell(result.budget_p95_us)
        );
    }
}

/// Microseconds as milliseconds with three decimals.
pub fn millis(micros: u64) -> String {
    format!("{}.{:03}", micros / 1_000, micros % 1_000)
}

impl Report {
    /// The Markdown summary: one row per operation, the runner it was measured on, the verdict.
    pub fn markdown(&self) -> String {
        let mut out = String::new();
        let verdict = if self.passed { "passed" } else { "FAILED" };
        let _ = writeln!(out, "## Volume run `{}`: {verdict}\n", self.scenario);
        let _ = writeln!(
            out,
            "Runner: {} ({} {}, {} CPUs). {} operations over {} sessions, seed {}, {:.1} s.\n",
            self.runner.name,
            self.runner.os,
            self.runner.arch,
            self.runner.cpus,
            self.operations,
            self.sessions,
            self.seed,
            self.elapsed_secs
        );
        let _ = writeln!(
            out,
            "Judged: the server-side p95 of the paced pass, {} people with one request each \
             every {} seconds. A dashboard of `analytics` is judged alone.\n",
            crate::paced::PEOPLE,
            crate::paced::EVERY.as_secs()
        );
        if !self.held_daily_jobs.is_empty() {
            let _ = writeln!(
                out,
                "Daily jobs held, so not measured: `{}`.\n",
                self.held_daily_jobs.join("`, `")
            );
        }
        table(&mut out, &self.results);
        out.push_str(&slowest_line(self.slowest_statement.as_ref()));
        for heap in &self.heap_fetches {
            let _ = writeln!(
                out,
                "\nMatched count of the board, {}: {} heap fetches for {} rows counted (reported only).",
                heap.count, heap.heap_fetches, heap.rows_counted
            );
        }
        if let Some(SettleOutcome::NotMeasured { not_measured }) = &self.settle_rate {
            let _ = writeln!(
                out,
                "\nRe-score children after one save: not measured: {not_measured} (reported only)."
            );
        }
        if let Some(SettleOutcome::Measured(rate)) = &self.settle_rate {
            let minutes: Vec<String> = rate.rates.iter().map(|r| format!("{r:.1}")).collect();
            let _ = writeln!(
                out,
                "\nRe-score children after one save: {:.1}/s on average over {} minutes \
                 ({} by minute), {} pending at the start, {} at the end (reported only).",
                rate.mean,
                rate.rates.len(),
                minutes.join(", "),
                rate.pending_start,
                rate.pending_end
            );
        }
        out.push_str(&crate::paced::markdown(&self.paced));
        if !self.without_pause.is_empty() {
            let _ = writeln!(
                out,
                "\n### Without a pause (latencies not judged)\n\n\
                 {} sessions in closed loops with no think time.\n",
                self.sessions
            );
            table(&mut out, &self.without_pause);
        }
        if !self.cpu.is_empty() {
            let _ = writeln!(out, "\nCPU of the slowest pass without a pause:");
            let _ = writeln!(out, "\n| Process | CPU s | Share of the CPUs % |");
            let _ = writeln!(out, "| :--- | ---: | ---: |");
            let number = |value: Option<f64>| {
                value.map_or_else(|| "n/a".to_owned(), |value| format!("{value:.1}"))
            };
            for cpu in &self.cpu {
                let _ = writeln!(
                    out,
                    "| {} | {} | {} |",
                    cpu.process,
                    number(cpu.seconds),
                    number(cpu.share_percent)
                );
            }
        }
        out.push_str(&crate::probe::markdown(&self.probes));
        out.push_str(&crate::locks::markdown(&self.blocking));
        if !self.failures.is_empty() {
            let _ = writeln!(out, "\nFailures:");
            for failure in &self.failures {
                let _ = writeln!(out, "- {failure}");
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPECS: [OperationSpec; 1] = [OperationSpec {
        name: "board_load",
        method: "GET",
        route: "/board",
    }];

    fn budgets(p95_ms: u64) -> Budgets {
        Budgets::parse(&format!(
            r#"{{"scenario":"t","p95_ms":{{"board_load":{p95_ms}}}}}"#
        ))
        .unwrap()
    }

    fn lines(count: u64, latency_us: u64, status: u16) -> Vec<RequestLine> {
        (0..count)
            .map(|_| RequestLine {
                method: "GET".to_owned(),
                route: "/board".to_owned(),
                status,
                latency_us,
            })
            .collect()
    }

    fn tally(requests: u64, errors: u64) -> Tally {
        let mut tally = Tally::default();
        tally.requests.insert("board_load", requests);
        if errors > 0 {
            tally.errors.insert("board_load", errors);
        }
        tally
    }

    #[test]
    fn a_p95_within_its_budget_passes() {
        let (results, failures) = evaluate(
            &SPECS,
            &budgets(150),
            &lines(100, 149_999, 200),
            &tally(100, 0),
        );
        assert!(failures.is_empty(), "{failures:?}");
        assert_eq!(results[0].p95_us, Some(149_999));
        assert!(results[0].within_budget);
    }

    #[test]
    fn a_p95_over_its_budget_fails() {
        let (_, failures) = evaluate(
            &SPECS,
            &budgets(150),
            &lines(100, 150_001, 200),
            &tally(100, 0),
        );
        assert_eq!(
            failures,
            ["board_load p95 150.001 ms is over its budget of 150.000 ms"]
        );
    }

    #[test]
    fn a_p95_over_its_budget_does_not_fail_the_pass_without_a_pause() {
        let (results, failures) = evaluate_unjudged(
            &SPECS,
            &budgets(150),
            &lines(100, 150_001, 200),
            &tally(100, 0),
        );
        assert!(failures.is_empty(), "{failures:?}");
        assert!(!results[0].within_budget);
    }

    #[test]
    fn an_error_fails_the_pass_without_a_pause() {
        let (_, failures) = evaluate_unjudged(
            &SPECS,
            &budgets(150),
            &lines(100, 1_000, 200),
            &tally(101, 1),
        );
        assert_eq!(failures, ["board_load had 1 errors"]);
    }

    #[test]
    fn any_error_fails_the_run() {
        let (_, failures) = evaluate(
            &SPECS,
            &budgets(150),
            &lines(100, 1_000, 200),
            &tally(101, 1),
        );
        assert_eq!(failures, ["board_load had 1 errors"]);
        let (_, failures) = evaluate(
            &SPECS,
            &budgets(150),
            &lines(100, 1_000, 500),
            &tally(100, 0),
        );
        assert!(
            failures.iter().any(|f| f.contains("had 100 errors")),
            "{failures:?}"
        );
    }

    #[test]
    fn a_log_that_misses_requests_fails_the_run() {
        let (_, failures) = evaluate(
            &SPECS,
            &budgets(150),
            &lines(90, 1_000, 200),
            &tally(100, 0),
        );
        assert_eq!(
            failures,
            ["the API logged 90 board_load requests; the sessions sent 100"]
        );
    }

    #[test]
    fn a_budget_for_an_operation_nobody_runs_fails_the_run() {
        let budgets =
            Budgets::parse(r#"{"scenario":"t","p95_ms":{"board_load":150,"ghost":5}}"#).unwrap();
        let (_, failures) = evaluate(&SPECS, &budgets, &lines(10, 1, 200), &tally(10, 0));
        assert_eq!(
            failures,
            ["the budgets file names ghost, which the scenario does not run"]
        );
    }

    #[test]
    fn the_figures_no_budget_judges_are_in_both_reports() {
        let report = Report {
            scenario: "t".to_owned(),
            runner: Runner::detect(),
            seed: 1,
            sessions: 1,
            operations: 1,
            elapsed_secs: 1.0,
            held_daily_jobs: vec!["resumes.recover", "webhooks.retention"],
            results: Vec::new(),
            heap_fetches: vec![HeapFetches {
                count: "time bounds",
                rows_counted: 120_000,
                heap_fetches: 95_109,
            }],
            settle_rate: Some(SettleOutcome::Measured(SettleRate {
                rates: vec![51.0, 52.0, 55.0, 56.0, 57.0],
                mean: 54.2,
                pending_start: 119_000,
                pending_end: 102_740,
            })),
            cpu: Vec::new(),
            slowest_statement: None,
            probes: Vec::new(),
            blocking: Vec::new(),
            paced: Vec::new(),
            without_pause: Vec::new(),
            passed: true,
            failures: Vec::new(),
        };
        assert!(report.markdown().contains(
            "Daily jobs held, so not measured: `resumes.recover`, `webhooks.retention`."
        ));
        assert!(report.markdown().contains(
            "Matched count of the board, time bounds: 95109 heap fetches for 120000 rows \
             counted (reported only)."
        ));
        assert!(report.markdown().contains(
            "Re-score children after one save: 54.2/s on average over 5 minutes \
             (51.0, 52.0, 55.0, 56.0, 57.0 by minute), 119000 pending at the start, 102740 at \
             the end (reported only)."
        ));
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["settle_rate"]["mean"], 54.2);
        assert_eq!(json["heap_fetches"][0]["heap_fetches"], 95_109);
        assert_eq!(json["heap_fetches"][0]["rows_counted"], 120_000);
        assert_eq!(json["passed"], true);

        let report = Report {
            settle_rate: Some(SettleOutcome::NotMeasured {
                not_measured: "cannot count the re-score children: closed".to_owned(),
            }),
            ..report
        };
        assert!(report.markdown().contains(
            "Re-score children after one save: not measured: cannot count the re-score \
             children: closed (reported only)."
        ));
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(
            json["settle_rate"]["not_measured"],
            "cannot count the re-score children: closed"
        );
    }

    #[test]
    fn the_slowest_statement_is_printed_next_to_its_limit() {
        assert_eq!(
            slowest_line(Some(&SlowestStatement {
                widget: "sources".to_owned(),
                ms: 3870.5,
                limit_ms: 5000.0,
            })),
            "\nSlowest analytics statement under load: 3870.500 ms (`sources`), \
             statement timeout 5000.000 ms.\n"
        );
        assert_eq!(slowest_line(None), "");
    }
}
