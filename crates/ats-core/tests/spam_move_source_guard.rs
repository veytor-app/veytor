//! Only the review of a spam cluster moves applications from the spam module, and only it moves
//! several jobs or more than 100 applications at once (spam spec §9 S3, ADR 0021 A4).

use std::fs;
use std::path::{Path, PathBuf};

fn sources(directory: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(directory).expect("read the sources") {
        let path = entry.expect("an entry").path();
        if path.is_dir() {
            sources(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
}

/// The source files of every crate whose code, comments aside, contains one of `needles`.
fn naming(needles: &[&str]) -> Vec<String> {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    for name in ["ats-core", "ats-api", "ats-workers", "ats-ee"] {
        sources(&crates.join(name).join("src"), &mut files);
    }
    let mut found: Vec<_> = files
        .into_iter()
        .filter(|path| {
            fs::read_to_string(path)
                .expect("a source file")
                .lines()
                .filter(|line| !line.trim_start().starts_with("//"))
                .any(|line| needles.iter().any(|needle| line.contains(needle)))
        })
        .map(|path| {
            let path = path.to_string_lossy().into_owned();
            path.split_once("/../").expect("under crates").1.to_owned()
        })
        .collect();
    found.sort();
    found
}

#[test]
fn only_the_review_calls_the_multi_job_move() {
    // `bulk.rs` defines it; `applications.rs` uses the module's internals, not this function.
    assert_eq!(
        naming(&["move_locked("]),
        [
            "ats-core/src/pipeline/bulk.rs",
            "ats-core/src/spam/review.rs",
        ]
    );
}

#[test]
fn the_spam_module_moves_applications_in_the_review_only() {
    let moving: Vec<_> = naming(&["move_locked", "move_stage", "bulk::"])
        .into_iter()
        .filter(|file| file.starts_with("ats-core/src/spam/"))
        .collect();
    assert_eq!(moving, ["ats-core/src/spam/review.rs"]);
}
