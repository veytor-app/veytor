//! Source tests of the synthetic detector (analytics and spam spec §9 S3, 5a and 3): it moves
//! nothing, writes no table of §8.4 rule 7, and is the only reader of the network marks.

use std::fs;
use std::path::{Path, PathBuf};

fn sources(directory: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
}

/// The text of a file with its white space collapsed, so a statement broken over lines reads
/// as one.
fn text(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn crate_sources(relative: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join(relative),
        &mut found,
    );
    found
}

#[test]
fn only_review_moves_applications_and_spam_writes_only_its_own_tables() {
    let mut files = crate_sources("src/spam");
    files.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/repo/spam_clusters.rs"));
    let written = [
        "applications",
        "stage_transitions",
        "stage_automation_runs",
        "application_fit_evaluations",
        "jobs",
        "candidates",
        "integrity_",
        "confirmation_email",
    ];
    for file in files {
        let source = text(&file);
        for table in written {
            for verb in ["INSERT INTO", "UPDATE", "DELETE FROM"] {
                assert!(
                    !source.contains(&format!("{verb} {table}")),
                    "{}: {verb} {table}",
                    file.display()
                );
            }
        }
        // The review alone may use the pipeline's multi-job entry point (ADR 0021 A4).
        // The detector and all other spam code must stay away from every move function.
        if file.ends_with("spam/review.rs") {
            assert_eq!(source.matches("pipeline::applications").count(), 1);
            assert!(source.contains("use crate::pipeline::applications::ApplicationError;"));
            assert_eq!(source.matches("move_locked").count(), 1);
            assert!(source.contains("bulk::move_locked("));
            for call in ["move_application", "bulk_move(", "move_stage"] {
                assert!(!source.contains(call), "{}: {call}", file.display());
            }
            continue;
        }
        for call in [
            "pipeline::applications",
            "move_application",
            "bulk_move(",
            "move_locked",
        ] {
            assert!(!source.contains(call), "{}: {call}", file.display());
        }
    }
}

#[test]
fn only_the_network_module_reads_the_marks() {
    for root in ["src", "../ats-api/src", "../ats-workers/src"] {
        for file in crate_sources(root) {
            if file.ends_with("spam/network.rs") {
                continue;
            }
            let source = text(&file);
            for read in ["FROM intake_network_marks", "JOIN intake_network_marks"] {
                assert!(!source.contains(read), "{}: {read}", file.display());
            }
        }
    }
}
