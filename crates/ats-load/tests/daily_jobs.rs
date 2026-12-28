//! The volume run holds the product's daily maintenance jobs (spec §7.9).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use ats_core::db;
use ats_core::testing::TestDatabase;
use ats_load::daily::{self, HELD};
use underway::{Job, To};

/// A worker of each queue finds nothing to start for a daily job, and starts every other task.
#[tokio::test]
async fn no_worker_starts_a_held_daily_job() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();

    daily::hold(&pool).await.unwrap();

    // `resumes.parse` comes from requests; `webhooks.recovery` runs every five minutes.
    let running = ["resumes.parse", "webhooks.recovery"];
    let queues = HELD
        .iter()
        .map(|job| (job.queue, false))
        .chain(running.map(|queue| (queue, true)));
    for (queue, starts) in queues {
        let job = Job::<(), ()>::builder()
            .step(|_, ()| async { To::done() })
            .name(queue)
            .pool(pool.clone())
            .build()
            .await
            .unwrap();
        job.enqueue(&()).await.unwrap();
        let started = job.worker().process_next_task().await.unwrap();
        assert_eq!(started.is_some(), starts, "{queue}");
    }
}

/// Every cron expression of the product that names its hour fires at most a few times a day: the
/// harness must hold each one. A new one fails here until [`HELD`] has it.
#[test]
fn every_daily_schedule_of_the_product_is_held() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut sources = Vec::new();
    for entry in std::fs::read_dir(&crates).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name() != "ats-load" {
            rust_files(&entry.path().join("src"), &mut sources);
        }
    }

    let mut found = BTreeSet::new();
    let mut queues = String::new();
    for path in sources {
        let source = std::fs::read_to_string(&path).unwrap();
        let file = path.strip_prefix(&crates).unwrap().display().to_string();
        for line in source.lines().map(str::trim) {
            if line.starts_with("//") {
                continue;
            }
            if line.contains("const ") {
                queues.push_str(line);
                queues.push('\n');
            }
            // The odd parts of a split on quotes are the string literals of the line.
            for literal in line.split('"').skip(1).step_by(2) {
                if names_its_hour(literal) {
                    found.insert((file.clone(), literal.to_owned()));
                }
            }
        }
    }

    let held: BTreeSet<_> = HELD
        .iter()
        .map(|job| (job.declared_in.to_owned(), job.schedule.to_owned()))
        .collect();
    assert_eq!(found, held, "a daily schedule and `HELD` differ");
    for job in HELD {
        let declared = format!(": &str = \"{}\";", job.queue);
        assert!(queues.contains(&declared), "no job is named {}", job.queue);
    }
}

#[test]
fn a_cron_expression_names_its_hour_or_runs_every_hour() {
    for daily in ["0 3 * * *", "0 30 3 * * *[UTC]", "0 15 1,13 * * 1"] {
        assert!(names_its_hour(daily), "{daily}");
    }
    for other in [
        "0 */5 * * * *[UTC]",
        "0 0 */6 * * *[UTC]",
        "0 17 * * * *[UTC]",
        "*/{seconds} * * * * *[UTC]",
        "a sentence of five plain words",
    ] {
        assert!(!names_its_hour(other), "{other}");
    }
}

/// Whether `text` is a cron expression, of five fields or six with seconds, whose hour is not
/// every hour (`*`) or every few hours (`*/n`).
fn names_its_hour(text: &str) -> bool {
    let expression = text.split('[').next().unwrap_or_default();
    let fields: Vec<&str> = expression.split_whitespace().collect();
    let cron = matches!(fields.len(), 5 | 6)
        && fields.iter().all(|field| {
            field
                .chars()
                .all(|c| c.is_ascii_digit() || "*/,-".contains(c))
        });
    cron && !fields[fields.len() - 4].starts_with('*')
}

fn rust_files(directory: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
}
