//! The CPU time that the API, PostgreSQL and this process each used during the load, read from
//! `/proc` of the machine the run measures on.

use std::fs;

use serde::Serialize;

/// The CPU time of one side of the run.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CpuTime {
    pub process: &'static str,
    /// `None` when the process is not visible on this machine.
    pub seconds: Option<f64>,
    /// The share of all the machine's CPUs over the length of the load.
    pub share_percent: Option<f64>,
}

/// The clock ticks each side had used when the snapshot was taken.
#[derive(Debug, Clone, Copy)]
pub struct Snapshot {
    api: Option<u64>,
    postgres: Option<u64>,
    load: Option<u64>,
}

/// The process of one `/proc/<pid>/stat` line: its name, its own ticks (user and system, every
/// thread), and the ticks of the children it has waited for.
fn parse_stat(stat: &str) -> Option<(&str, u64, u64)> {
    // The name is in parentheses and may itself hold spaces and parentheses.
    let (head, tail) = stat.rsplit_once(')')?;
    let name = head.split_once('(')?.1;
    let fields: Vec<&str> = tail.split_whitespace().collect();
    let tick = |index: usize| fields.get(index)?.parse::<u64>().ok();
    Some((name, tick(11)? + tick(12)?, tick(13)? + tick(14)?))
}

fn own_ticks(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_stat(&stat).map(|(_, own, _)| own)
}

/// Every `postgres` process of the machine, the server's container included. A backend that
/// exits adds its time to its parent's waited-for ticks, so a difference of two snapshots keeps
/// it.
fn postgres_ticks() -> Option<u64> {
    let mut total = None;
    for entry in fs::read_dir("/proc").ok()?.flatten() {
        let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        if let Some(("postgres", own, waited)) = parse_stat(&stat) {
            *total.get_or_insert(0) += own + waited;
        }
    }
    total
}

impl Snapshot {
    pub fn take(api_pid: u32) -> Self {
        Self {
            api: own_ticks(api_pid),
            postgres: postgres_ticks(),
            load: own_ticks(std::process::id()),
        }
    }

    /// The time each side used since `earlier`, over a load of `elapsed_secs` on `cpus` CPUs.
    pub fn since(&self, earlier: &Self, elapsed_secs: f64, cpus: usize) -> Vec<CpuTime> {
        let per_second = ticks_per_second();
        [
            ("API", earlier.api, self.api),
            ("PostgreSQL", earlier.postgres, self.postgres),
            ("ats-load", earlier.load, self.load),
        ]
        .into_iter()
        .map(|(process, before, after)| {
            let seconds = before
                .zip(after)
                .map(|(before, after)| after.saturating_sub(before) as f64 / per_second);
            let share_percent = seconds.map(|used| used * 100.0 / (elapsed_secs * cpus as f64));
            CpuTime {
                process,
                seconds,
                share_percent,
            }
        })
        .collect()
    }
}

/// The unit of the ticks in `/proc`; 100 on the usual Linux build when `getconf` cannot say.
fn ticks_per_second() -> f64 {
    std::process::Command::new("getconf")
        .arg("CLK_TCK")
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok()?.trim().parse().ok())
        .unwrap_or(100.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stat_line_yields_the_name_and_both_tick_pairs() {
        let line = "42 (postgres: a) b) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 20 0 1";
        assert_eq!(parse_stat(line), Some(("postgres: a) b", 23, 27)));
        assert_eq!(parse_stat("not a stat line"), None);
    }

    #[test]
    fn a_snapshot_difference_is_in_seconds_and_a_share_of_the_cpus() {
        let earlier = Snapshot {
            api: Some(100),
            postgres: None,
            load: Some(0),
        };
        let later = Snapshot {
            api: Some(300),
            postgres: Some(5),
            load: Some(0),
        };
        let used = later.since(&earlier, 2.0, 4);
        let per_second = ticks_per_second();
        assert_eq!(used[0].seconds, Some(200.0 / per_second));
        assert_eq!(
            used[0].share_percent,
            Some(200.0 / per_second * 100.0 / 8.0)
        );
        assert_eq!(used[1].seconds, None);
    }

    #[test]
    fn this_process_is_visible() {
        assert!(own_ticks(std::process::id()).is_some());
    }
}
