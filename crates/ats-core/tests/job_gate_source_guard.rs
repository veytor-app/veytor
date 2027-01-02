//! No statement locks a job row past the job gate (ADR 0005 §1) without being named here: a
//! writer or a scoring transaction takes the gate before the row, in the same function, and
//! every other `FOR SHARE` user of the row is listed by name.

use std::fs;
use std::path::{Path, PathBuf};

/// The functions that lock the job row behind the gate.
const GATED: [&str; 7] = [
    "assessments/runner.rs progression",
    "calibration/recovery.rs lock_run",
    "calibration/rescore.rs batch",
    "repo/jobs.rs get_for_no_key_update",
    "repo/jobs.rs get_for_scoring",
    "repo/jobs.rs get_for_update",
    "repo/pipeline.rs lock_job_for_stage_write",
];

/// The `FOR SHARE` users that are not a stream of background scoring work, and so take no gate:
/// assessment invitations and resends, intake, offers, referrals and messaging, and talent
/// rediscovery, whose lease admits one run of an organization at a time, through [`SHARE`].
const UNGATED: [&str; 1] = ["repo/jobs.rs get_for_share"];
const SHARE: &str = "jobs::get_for_share(";
const SHARE_USERS: [&str; 18] = [
    "assessments/staff.rs",
    "fast_apply/confirmation.rs",
    "fast_apply/confirmation/phone.rs",
    "fast_apply/intake/tx.rs",
    "messaging/inbound.rs",
    "messaging/start.rs",
    "offers/transitions.rs",
    "offers/transitions.rs",
    "offers/transitions.rs",
    "pipeline/applications.rs",
    "referrals/mod.rs",
    "resumes/inbound/mod.rs",
    // Staff intake checks the open job after the candidate lock. Sequence writes
    // hold the job's country and language stable while checking the guardrail.
    "routes/outreach.rs",
    "routes/outreach.rs",
    "routes/outreach.rs",
    "talent/rediscovery/run.rs",
    "talent/rediscovery/run.rs",
    "talent/rediscovery/staff.rs",
];

fn sources(directory: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(directory).expect("read the sources") {
        let path = entry.expect("an entry").path();
        // The fixtures of the tests lock as a test needs.
        let fixtures = path.ends_with("testing") || path.ends_with("testing.rs");
        if path.is_dir() && !fixtures {
            sources(&path, found);
        } else if !fixtures && path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
}

/// Whether `text` holds a statement that takes a row lock on `jobs` that a writer's lock
/// conflicts with. A statement is what one string literal holds.
fn locks_a_job(text: &str) -> bool {
    text.split('"').skip(1).step_by(2).any(|literal| {
        let sql = format!(
            " {} ",
            literal.split_whitespace().collect::<Vec<_>>().join(" ")
        );
        let reads_jobs = ["FROM jobs ", "FROM public.jobs ", "JOIN jobs "]
            .iter()
            .any(|from| sql.contains(from));
        let lock = ["FOR UPDATE", "FOR NO KEY UPDATE", "FOR SHARE"]
            .iter()
            .any(|clause| sql.contains(clause));
        reads_jobs && lock
    })
}

/// The name a line declares after `keyword`, when it declares one.
fn declared<'a>(line: &'a str, keyword: &str) -> Option<&'a str> {
    let line = line.trim_start();
    let line = match line.strip_prefix("pub") {
        Some(rest) => rest.split_once(' ')?.1,
        None => line,
    };
    let line = line.strip_prefix("async ").unwrap_or(line);
    line.strip_prefix(keyword)?
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .next()
}

#[test]
fn every_lock_of_a_job_row_is_behind_the_gate_or_named() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    for name in ["ats-core", "ats-api", "ats-workers", "ats-ee"] {
        sources(&crates.join(name).join("src"), &mut files);
    }
    let (mut gated, mut ungated, mut share_users) = (Vec::new(), Vec::new(), Vec::new());
    for path in files {
        let text = fs::read_to_string(&path).expect("a source file");
        let text: String = text
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .map(|line| format!("{line}\n"))
            .collect();
        let name = path.to_string_lossy();
        let name = name.split_once("/src/").expect("under src").1.to_owned();
        for _ in text.matches(SHARE) {
            share_users.push(name.clone());
        }

        // The constants that hold a locking statement, then each function with its body.
        let mut constants = Vec::new();
        let mut functions: Vec<(String, String)> = Vec::new();
        let mut lines = text.lines();
        while let Some(line) = lines.next() {
            if let Some(constant) = declared(line, "const ") {
                let mut body = line.to_owned();
                while !body.trim_end().ends_with(';') {
                    let Some(next) = lines.next() else { break };
                    body = format!("{body}\n{next}");
                }
                if locks_a_job(&body) {
                    constants.push(constant.to_owned());
                }
            } else if let Some(function) = declared(line, "fn ") {
                functions.push((function.to_owned(), line.to_owned()));
            } else if let Some((_, body)) = functions.last_mut() {
                body.push('\n');
                body.push_str(line);
            }
        }
        for (function, body) in functions {
            let locks = locks_a_job(&body)
                || constants
                    .iter()
                    .any(|constant| body.contains(constant.as_str()));
            if !locks {
                continue;
            }
            let site = format!("{name} {function}");
            if body.contains("job_gate::lock(") || body.contains("job_gate::share(") {
                gated.push(site);
            } else {
                ungated.push(site);
            }
        }
    }
    gated.sort();
    ungated.sort();
    share_users.sort();
    assert_eq!(gated, GATED);
    assert_eq!(
        ungated, UNGATED,
        "a lock of the job row that skips the gate"
    );
    assert_eq!(
        share_users, SHARE_USERS,
        "a FOR SHARE user that is not listed"
    );
}
