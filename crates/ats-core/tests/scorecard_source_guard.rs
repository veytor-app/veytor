//! Fail closed on new code paths to scorecard evaluation content (ADR 0008 §4).

use std::fs;
use std::path::Path;

use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{Expr, Lit, Token, parse::Parser};

const TABLE: &str = "scorecard_submissions";
const VISIBILITY: &str = "crates/ats-core/src/scorecards/visibility/";
const STATUS: &str = "crates/ats-core/src/scorecards/statuses.rs";
const MIGRATION: &str = "migrations/20261227000000_blind_scorecards.sql";

// These exact test files contain guard fixtures, deliberately invalid schema writes,
// independent row recounts, registry ownership assertions, or tenant-switch persistence
// assertions. No production accessor is exempted.
const FIXTURES: &[&str] = &[
    "crates/ats-core/tests/scorecard_source_guard.rs",
    "crates/ats-core/tests/scorecard_schema.rs",
    "crates/ats-core/tests/scorecard_lifecycle.rs",
    "crates/ats-core/tests/scorecard_properties.rs",
    "crates/ats-api/tests/isolation/switches.rs",
];

const WRITERS: &[&str] = &[
    "crates/ats-core/src/scorecards/visibility/panel.rs",
    "crates/ats-core/src/scorecards/visibility/submission.rs",
    "crates/ats-core/src/scorecards/visibility/provider.rs",
];

#[derive(Default)]
struct Strings {
    literals: Vec<String>,
    constructed: Vec<String>,
}

fn literal_text(argument: &Expr) -> Option<String> {
    match argument {
        Expr::Lit(literal) => match &literal.lit {
            Lit::Str(value) => Some(value.value()),
            _ => None,
        },
        Expr::Macro(expression) if expression.mac.path.is_ident("concat") => {
            let arguments = Punctuated::<Expr, Token![,]>::parse_terminated
                .parse2(expression.mac.tokens.clone())
                .ok()?;
            Some(
                arguments
                    .iter()
                    .filter_map(literal_text)
                    .collect::<String>(),
            )
        }
        _ => None,
    }
}

impl<'ast> Visit<'ast> for Strings {
    fn visit_lit_str(&mut self, literal: &'ast syn::LitStr) {
        self.literals.push(literal.value().to_ascii_lowercase());
    }

    fn visit_macro(&mut self, expression: &'ast syn::Macro) {
        let name = expression
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string());
        if let Ok(arguments) =
            Punctuated::<Expr, Token![,]>::parse_terminated.parse2(expression.tokens.clone())
        {
            if matches!(name.as_deref(), Some("concat" | "format" | "format_args")) {
                let joined = arguments
                    .iter()
                    .filter_map(literal_text)
                    .collect::<String>()
                    .to_ascii_lowercase();
                self.constructed.push(joined.clone());
                self.literals.push(joined);
            }
            // Also visit SQL macro arguments, such as a future sqlx::query! call.
            for argument in &arguments {
                self.visit_expr(argument);
            }
        }
        visit::visit_macro(self, expression);
    }
}

fn words(text: &str) -> Vec<&str> {
    text.split(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
        .filter(|word| !word.is_empty())
        .collect()
}

/// Whole-row projections, including the qualified and aggregate wildcard forms. Multiplication
/// of a timestamp's epoch by a constant remains permitted.
fn wildcard(sql: &str) -> bool {
    let mut tokens = Vec::new();
    let mut word = String::new();
    for character in sql.chars() {
        if character.is_ascii_alphanumeric() || character == '_' {
            word.push(character);
            continue;
        }
        if !word.is_empty() {
            tokens.push(std::mem::take(&mut word));
        }
        if matches!(character, '*' | '.' | ',' | '(' | ')') {
            tokens.push(character.to_string());
        }
    }
    if !word.is_empty() {
        tokens.push(word);
    }
    tokens.windows(2).any(|pair| {
        (pair[1] == "*"
            && matches!(
                pair[0].as_str(),
                "select" | "returning" | "distinct" | "all" | "." | "," | "("
            ))
            || (pair[0] == "*" && matches!(pair[1].as_str(), "from" | "," | ")"))
    })
}

fn table_write(sql: &str) -> bool {
    let tokens = words(sql);
    tokens.iter().enumerate().any(|(index, word)| {
        let offset = match *word {
            "update" | "truncate" => 1,
            "insert" if tokens.get(index + 1) == Some(&"into") => 2,
            "delete" if tokens.get(index + 1) == Some(&"from") => 2,
            _ => return false,
        };
        let Some(tail) = tokens.get(index + offset..) else {
            return false;
        };
        tail.iter()
            .copied()
            .find(|token| !matches!(*token, "only" | "public"))
            == Some(TABLE)
    })
}

fn inspect(path: &str, source: &str) -> Vec<&'static str> {
    let source_lower = source.to_ascii_lowercase();
    let mut strings = Strings::default();
    if path.ends_with(".rs") {
        // Rust strings include escaped/raw literals and macro arguments, which are parsed
        // rather than looking for a handful of textual spellings of concat!.
        let parsed =
            syn::parse_file(source).unwrap_or_else(|error| panic!("cannot parse {path}: {error}"));
        strings.visit_file(&parsed);
    } else {
        strings.literals.push(source_lower.clone());
    }
    let references = source_lower.contains(TABLE)
        || strings
            .literals
            .iter()
            .any(|literal| literal.contains(TABLE));
    if !references || FIXTURES.contains(&path) {
        return Vec::new();
    }
    let mut errors = Vec::new();
    if path.starts_with("migrations/") {
        let tokens = words(&source_lower);
        if tokens.contains(&"rename") {
            errors.push("renaming content tables or their columns");
        }
        if path != MIGRATION
            && tokens.contains(&"create")
            && tokens
                .iter()
                .any(|word| matches!(*word, "view" | "rule" | "function" | "trigger"))
        {
            errors.push("content-access migration object");
        }
        return errors;
    }

    if path != STATUS && !path.starts_with(VISIBILITY) {
        errors.push("content table reference outside the visibility boundary");
        return errors;
    }
    if path == STATUS
        && !strings
            .literals
            .iter()
            .any(|literal| literal.contains(TABLE))
    {
        errors.push("unparsed content table query in status repository");
    }
    for literal in strings
        .literals
        .iter()
        .filter(|literal| literal.contains(TABLE))
    {
        if table_write(literal) && !WRITERS.contains(&path) {
            errors.push("content table write outside reviewed writers");
        }
        if path == STATUS {
            let tokens = words(literal);
            if tokens.iter().any(|word| {
                matches!(
                    *word,
                    "ratings"
                        | "recommendation"
                        | "notes"
                        | "template_snapshot"
                        | "row_to_json"
                        | "to_jsonb"
                )
            }) || wildcard(literal)
            {
                errors.push("content or whole-row projection in status repository");
            }
        }
    }
    if path == STATUS && !strings.constructed.is_empty() {
        errors.push("constructed column list in status repository");
    }
    errors
}

fn scan(root: &Path, directory: &Path, errors: &mut Vec<String>) {
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name != "target") {
                scan(root, &path, errors);
            }
        } else {
            let relative = path.strip_prefix(root).unwrap().to_str().unwrap();
            let bytes = fs::read(&path).unwrap();
            let source = String::from_utf8_lossy(&bytes);
            for violation in inspect(relative, &source) {
                errors.push(format!("{relative}: {violation}"));
            }
        }
    }
}

#[test]
fn every_scorecard_content_accessor_and_writer_is_reviewed() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let mut errors = Vec::new();
    scan(root, &root.join("crates"), &mut errors);
    scan(root, &root.join("migrations"), &mut errors);
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

#[test]
fn the_guard_rejects_bypasses_of_each_rule() {
    for (path, fixture, expected) in [
        (
            STATUS,
            r#"const Q: &str = "SELECT * FROM scorecard_submissions";"#,
            "content or whole-row projection in status repository",
        ),
        (
            STATUS,
            r#"const Q: &str = "SELECT DISTINCT * FROM scorecard_submissions";"#,
            "content or whole-row projection in status repository",
        ),
        (
            STATUS,
            r#"fn q() { sqlx::query!("SELECT ratings FROM scorecard_submissions"); }"#,
            "content or whole-row projection in status repository",
        ),
        (
            STATUS,
            r#"const Q: &str = "SELECT row_to_json(s) FROM scorecard_submissions s";"#,
            "content or whole-row projection in status repository",
        ),
        (
            STATUS,
            r#"const Q: &str = "SELECT to_jsonb(s) FROM scorecard_submissions s";"#,
            "content or whole-row projection in status repository",
        ),
        (
            STATUS,
            r#"const Q: &str = "SELECT s.* FROM scorecard_submissions s";"#,
            "content or whole-row projection in status repository",
        ),
        (
            STATUS,
            r#"const Q: &str = "SELECT notes FROM scorecard_submissions";"#,
            "content or whole-row projection in status repository",
        ),
        (
            STATUS,
            r#"fn q(columns: &str) { format!("SELECT {columns} FROM scorecard_submissions"); }"#,
            "constructed column list in status repository",
        ),
        (
            STATUS,
            r#"const Q: &str = concat!("SELECT id FROM ", "scorecard_", "submissions");"#,
            "constructed column list in status repository",
        ),
        (
            "migrations/20261228000000_view.sql",
            "CREATE MATERIALIZED VIEW hidden AS SELECT * FROM scorecard_submissions;",
            "content-access migration object",
        ),
        (
            "migrations/20261228000000_rule.sql",
            "CREATE RULE hidden AS ON INSERT TO scorecard_submissions DO NOTHING;",
            "content-access migration object",
        ),
        (
            "migrations/20261228000000_rename.sql",
            "ALTER TABLE scorecard_submissions RENAME COLUMN notes TO memo;",
            "renaming content tables or their columns",
        ),
        (
            "crates/ats-core/query.sql",
            "SELECT notes FROM scorecard_submissions;",
            "content table reference outside the visibility boundary",
        ),
        (
            "crates/ats-api/src/leak.rs",
            r#"const Q: &str = "SELECT notes FROM SCORECARD_SUBMISSIONS";"#,
            "content table reference outside the visibility boundary",
        ),
        (
            "crates/ats-api/src/leak.rs",
            r#"const Q: &str = concat!("SELECT notes FROM score", concat!("card_", "submissions"));"#,
            "content table reference outside the visibility boundary",
        ),
        (
            "crates/ats-api/src/leak.rs",
            r#"const Q: &str = concat!("SELECT notes FROM scorecard_", "submissions");"#,
            "content table reference outside the visibility boundary",
        ),
        (
            "crates/ats-core/src/scorecards/visibility/mod.rs",
            r#"const Q: &str = "UPDATE scorecard_submissions SET status = 'submitted'";"#,
            "content table write outside reviewed writers",
        ),
        (
            STATUS,
            r#"const Q: &str = "DELETE FROM scorecard_submissions WHERE id = $1";"#,
            "content table write outside reviewed writers",
        ),
    ] {
        assert!(
            inspect(path, fixture).contains(&expected),
            "fixture escaped: {fixture}"
        );
    }
    assert!(inspect(STATUS, r#"const Q: &str = "SELECT (extract(epoch FROM requested_at) * 1000000)::bigint, status FROM scorecard_submissions";"#).is_empty());
}
