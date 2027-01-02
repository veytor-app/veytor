//! Differential testing oracle.
//!
//! **Edition parity** (spec §9.3, ADR 0003 §5): one scripted scenario ([`scenario`]) runs
//! against the Community binary (`ats-api`) and the Enterprise binary, and each run, normalized
//! ([`normalize`]), must reproduce the committed transcript, `transcripts/edition-parity.txt`.
//! The Community test job runs it against `ats-api` (`crates/ats-api/tests/edition_parity.rs`)
//! and the Enterprise test job also against the Enterprise binary, from the Enterprise package's
//! tests. This crate names neither package: each test passes its binary's path.
//!
//! **Match score** (resume matching spec §6.7): [`fit`] holds the in-memory reference scorer.
//!
//! `UPDATE_TRANSCRIPT=1` writes the transcript instead of comparing; it refuses to run under CI
//! (`CI` set), so CI only ever compares.

pub mod fit;
pub mod normalize;
pub mod scenario;
pub mod screening;
pub mod server;
pub mod talent_search;

use std::path::{Path, PathBuf};

use normalize::Editions;

pub use scenario::ORGANIZATION_ID;
pub use server::Binary;

/// The committed transcript.
pub fn transcript_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("transcripts/edition-parity.txt")
}

/// Runs the edition parity scenario against `binary`, whose database is `database_url` (fresh
/// and empty; `serve` migrates it), with `license_key` configured, and checks the transcript
/// with the edition and the modules normalized.
pub async fn assert_edition_parity(
    binary: impl AsRef<Path>,
    database_url: &str,
    license_key: Option<String>,
) {
    let transcript = run(binary, database_url, license_key, Editions::Normalize).await;
    check_transcript(
        &transcript,
        &transcript_path(),
        std::env::var("UPDATE_TRANSCRIPT").ok().as_deref() == Some("1"),
        std::env::var_os("CI").is_some(),
    );
}

/// The differential proof of graceful fallback (enterprise license spec §10, D2): the same
/// scenario with the edition and the modules left as answered must read as the Community
/// Edition, so every binary that passes this produces the same transcript. `public_as_community`
/// is for a run whose install holds another organization's valid license.
pub async fn assert_fallback_parity(
    binary: impl AsRef<Path>,
    database_url: &str,
    license_key: Option<String>,
    public_as_community: bool,
) {
    let editions = Editions::Keep {
        public_as_community,
    };
    let transcript = run(binary, database_url, license_key, editions).await;
    let committed = std::fs::read_to_string(transcript_path()).expect("the committed transcript");
    let community = committed.replace(r#""edition": "<edition>""#, r#""edition": "community""#);
    if let Some(difference) = first_difference(&community, &transcript) {
        panic!("the run differs from the Community Edition:\n{difference}");
    }
}

async fn run(
    binary: impl AsRef<Path>,
    database_url: &str,
    license_key: Option<String>,
    editions: Editions,
) -> String {
    scenario::run(
        &Binary {
            path: binary.as_ref().to_path_buf(),
            database_url: database_url.to_owned(),
            license_key,
        },
        editions,
    )
    .await
}

/// Compares `actual` with the file at `path`, or writes it there when `update` is set. Updating
/// under CI panics: CI never regenerates the transcript.
pub fn check_transcript(actual: &str, path: &Path, update: bool, ci: bool) {
    if update {
        assert!(
            !ci,
            "UPDATE_TRANSCRIPT=1 under CI: CI compares the committed transcript and never regenerates it"
        );
        std::fs::write(path, actual)
            .unwrap_or_else(|err| panic!("write {}: {err}", path.display()));
        return;
    }
    let expected = std::fs::read_to_string(path).unwrap_or_else(|err| {
        panic!(
            "read {}: {err}; generate it with UPDATE_TRANSCRIPT=1",
            path.display()
        )
    });
    if let Some(difference) = first_difference(&expected, actual) {
        panic!(
            "the run does not reproduce {} (regenerate with UPDATE_TRANSCRIPT=1 only for an intended contract change):\n{difference}",
            path.display()
        );
    }
}

/// The first line where `actual` differs from `expected`, with a little context; `None` when
/// they are equal.
fn first_difference(expected: &str, actual: &str) -> Option<String> {
    if expected == actual {
        return None;
    }
    let expected_lines: Vec<&str> = expected.lines().collect();
    let actual_lines: Vec<&str> = actual.lines().collect();
    let at = expected_lines
        .iter()
        .zip(&actual_lines)
        .position(|(e, a)| e != a)
        .unwrap_or(expected_lines.len().min(actual_lines.len()));
    let from = at.saturating_sub(3);
    let context = expected_lines[from..at].join("\n");
    Some(format!(
        "line {}:\n{context}\n- expected: {}\n+ actual:   {}",
        at + 1,
        expected_lines.get(at).copied().unwrap_or("<end of file>"),
        actual_lines.get(at).copied().unwrap_or("<end of file>"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_transcripts_have_no_difference() {
        assert_eq!(first_difference("a\nb\n", "a\nb\n"), None);
    }

    #[test]
    fn the_first_differing_line_is_reported() {
        let difference = first_difference("a\nb\nc\n", "a\nB\nc\n").unwrap();
        assert!(difference.starts_with("line 2:"), "{difference}");
        assert!(difference.contains("- expected: b"), "{difference}");
        assert!(difference.contains("+ actual:   B"), "{difference}");
        let shorter = first_difference("a\nb\n", "a\n").unwrap();
        assert!(shorter.contains("+ actual:   <end of file>"), "{shorter}");
    }

    #[test]
    fn update_writes_and_compare_reads_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.txt");
        check_transcript("one\n", &path, true, false);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\n");
        check_transcript("one\n", &path, false, false);
        let mismatch = std::panic::catch_unwind(|| check_transcript("two\n", &path, false, false));
        assert!(mismatch.is_err());
    }

    #[test]
    fn ci_never_regenerates_the_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.txt");
        std::fs::write(&path, "committed\n").unwrap();
        let refused = std::panic::catch_unwind(|| check_transcript("new\n", &path, true, true));
        assert!(refused.is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "committed\n");
    }
}
