//! No Rust code writes the stored stage counts but the fold (ADR 0008 §6): the database's
//! triggers write every change, so no writer can forget one or count one twice.

use std::fs;
use std::path::Path;

const TABLE: &str = "pipeline_stage_count_entries";
const FOLD: &str = "crates/ats-core/src/pipeline/counts.rs";

/// The writes of the table that `source` holds, whatever their case and line breaks.
fn writes(source: &str) -> Vec<String> {
    let text = source
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
        .replace("public.", "")
        .replace("/*tenant*/", "");
    [
        "insert into",
        "update",
        "delete from",
        "truncate",
        "truncate table",
        "copy",
    ]
    .iter()
    .map(|verb| format!("{verb} {TABLE}"))
    .filter(|write| text.contains(write.as_str()))
    .collect()
}

fn check(root: &Path, directory: &Path, found: &mut Vec<String>) {
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            check(root, &path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            let name = path.strip_prefix(root).unwrap().to_string_lossy();
            if name != FOLD {
                for write in writes(&fs::read_to_string(&path).unwrap()) {
                    found.push(format!("{name}: {write}"));
                }
            }
        }
    }
}

#[test]
fn only_the_fold_writes_the_stored_counts() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut found = Vec::new();
    for member in fs::read_dir(root.join("crates")).unwrap() {
        let sources = member.unwrap().path().join("src");
        check(&root, &sources, &mut found);
    }
    assert_eq!(found, Vec::<String>::new());
    assert!(
        !writes(&fs::read_to_string(root.join(FOLD)).unwrap()).is_empty(),
        "the guard reads the statements it looks for"
    );
}

#[test]
fn the_guard_sees_a_write_across_lines() {
    assert_eq!(
        writes("\"INSERT\n    INTO public.pipeline_stage_count_entries (delta)\"").len(),
        1
    );
    assert!(writes("SELECT sum(delta) FROM pipeline_stage_count_entries").is_empty());
}
