//! Fail closed on new code paths to scorecard evaluation content (ADR 0008 §4).

use std::fs;
use std::path::Path;

use sha2::{Digest, Sha256};
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{Expr, Lit, Token, parse::Parser};

const TABLE: &str = "scorecard_submissions";
const VISIBILITY: &str = "crates/ats-core/src/scorecards/visibility/";
const STATUS: &str = "crates/ats-core/src/scorecards/statuses.rs";
const MIGRATION: &str = "migrations/20261227000000_blind_scorecards.sql";
const MIGRATION_SHA256: &str = "a0f8fd0fbf588ff38d9d942698affe96799357702668c7ce3f583c928cf54384";
const UNREVIEWED_MIGRATION: &str = "content table reference in an unreviewed migration";
const CHANGED_MIGRATION: &str = "reviewed migration content changed";

// Reviewed status-only statements. A change to any selected expression or a new
// query requires review of the entire statement, including nested projections.
const APPROVED_STATUS_SQL: &[&str] = &[
    r#"
SELECT s.stage_id, s.interviewer_user_id, u.display_name, s.status,
    (extract(epoch FROM s.requested_at) * 1000000)::bigint AS requested_at,
    (extract(epoch FROM s.submitted_at) * 1000000)::bigint AS submitted_at
FROM scorecard_submissions s
JOIN users u ON u.organization_id = s.organization_id AND u.id = s.interviewer_user_id
WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2 AND s.application_id = $3
ORDER BY s.stage_id, u.display_name COLLATE "C", s.interviewer_user_id"#,
    r#"
UPDATE applications a
SET scorecards_requested = counts.requested,
    scorecards_submitted = counts.submitted
FROM (
    SELECT count(id) FILTER (WHERE status = 'requested') AS requested,
           count(id) FILTER (WHERE status = 'submitted') AS submitted
    FROM scorecard_submissions
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND application_id = $3
) counts
WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.id = $3"#,
    r#"
SELECT s.id, s.application_id, a.candidate_id, c.full_name, s.job_id, j.title,
    s.stage_id, stage.default_key, stage.name, s.status,
    (extract(epoch FROM s.requested_at) * 1000000)::bigint AS requested_at,
    (extract(epoch FROM s.submitted_at) * 1000000)::bigint AS submitted_at
FROM scorecard_submissions s
JOIN applications a ON (a.organization_id, a.business_unit_id, a.job_id, a.id) =
    (s.organization_id, s.business_unit_id, s.job_id, s.application_id)
JOIN candidates c ON (c.organization_id, c.business_unit_id, c.id) =
    (a.organization_id, a.business_unit_id, a.candidate_id)
JOIN jobs j ON (j.organization_id, j.business_unit_id, j.id) =
    (s.organization_id, s.business_unit_id, s.job_id)
JOIN pipeline_stages stage ON (stage.organization_id, stage.business_unit_id, stage.job_id, stage.id) =
    (s.organization_id, s.business_unit_id, s.job_id, s.stage_id)
WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2 AND s.interviewer_user_id = $3
    AND ($4::text IS NULL OR s.status = $4)
    AND ($5::bigint IS NULL OR (s.requested_at, s.id) <
       (to_timestamp($5::bigint / 1000000) + ($5 % 1000000) * interval '1 microsecond', $6))
ORDER BY s.requested_at DESC, s.id DESC
LIMIT $7"#,
    // The feedback metrics of the analytics dashboard: counts, rates, and durations.
    r#"
WITH counted AS (
    SELECT job_id,
           count(*) FILTER (WHERE requested_at >= to_timestamp($3::float8 / 1000000)
               AND requested_at < to_timestamp($4::float8 / 1000000)
               AND requested_at <= to_timestamp($5::float8 / 1000000)) AS requested,
           count(*) FILTER (WHERE status = 'submitted'
               AND submitted_at >= to_timestamp($3::float8 / 1000000)
               AND submitted_at < to_timestamp($4::float8 / 1000000)
               AND submitted_at <= to_timestamp($5::float8 / 1000000)) AS submitted,
           count(*) FILTER (WHERE status = 'submitted'
               AND submitted_at >= to_timestamp($3::float8 / 1000000)
               AND submitted_at < to_timestamp($4::float8 / 1000000)
               AND submitted_at <= to_timestamp($5::float8 / 1000000)
               AND floor(extract(epoch FROM submitted_at) - extract(epoch FROM requested_at))
                   <= $6::int * 3600) AS within_sla,
           count(*) FILTER (WHERE status = 'requested'
               AND requested_at + $6::int * interval '1 hour'
                   < to_timestamp($5::float8 / 1000000)) AS overdue
    FROM scorecard_submissions
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2)
    GROUP BY GROUPING SETS ((job_id), ())
)
SELECT c.job_id, j.title, c.requested, c.submitted,
       veytor_round2(c.within_sla * 100, c.submitted) AS within_sla_rate, c.within_sla, c.overdue
FROM counted c
LEFT JOIN jobs j ON j.organization_id = $1 AND j.business_unit_id = ANY($2) AND j.id = c.job_id
WHERE c.job_id IS NULL OR c.requested + c.submitted + c.overdue > 0
ORDER BY c.job_id IS NOT NULL, c.requested DESC, j.title COLLATE "C", c.job_id
LIMIT 501"#,
    r#"
SELECT n, veytor_round2(sorted[(n + 1) / 2] + sorted[n / 2 + 1], 2 * 3600) AS median,
       veytor_round2(total, n * 3600) AS mean
FROM (
    SELECT array_agg(seconds ORDER BY seconds) AS sorted, count(*) AS n, sum(seconds) AS total
    FROM (
        SELECT floor(extract(epoch FROM submitted_at) - extract(epoch FROM requested_at)) AS seconds
        FROM scorecard_submissions
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2) AND status = 'submitted'
          AND submitted_at >= to_timestamp($3::float8 / 1000000)
          AND submitted_at < to_timestamp($4::float8 / 1000000)
          AND submitted_at <= to_timestamp($5::float8 / 1000000)
    ) latencies
) d"#,
];

// These exact test files contain guard fixtures, deliberately invalid schema writes,
// independent row recounts, registry ownership assertions, or tenant-switch persistence
// assertions, plus the volume harness's seed and recount (a load dataset for a test database).
// No production accessor is exempted.
const FIXTURES: &[&str] = &[
    "crates/ats-core/tests/scorecard_source_guard.rs",
    "crates/ats-core/tests/scorecard_schema.rs",
    "crates/ats-core/tests/scorecard_lifecycle.rs",
    "crates/ats-core/tests/scorecard_properties.rs",
    "crates/ats-core/tests/tenancy.rs",
    "crates/ats-api/tests/isolation/switches.rs",
    "crates/ats-load/scenarios/pipeline-board/seed.sql",
    "crates/ats-load/src/scenario/pipeline_board.rs",
    "crates/ats-load/tests/pipeline_board_seed.rs",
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

    fn visit_expr_binary(&mut self, expression: &'ast syn::ExprBinary) {
        if matches!(expression.op, syn::BinOp::Add(_)) {
            let mut parts = Strings::default();
            visit::visit_expr_binary(&mut parts, expression);
            let joined = parts.literals.concat();
            if joined.contains(TABLE) {
                self.constructed.push(joined.clone());
                self.literals.push(joined);
            }
        }
        visit::visit_expr_binary(self, expression);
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

// SQL comments are whitespace, including nested block comments. Strings are
// lexed as PostgreSQL reads them: ordinary and escape strings, quoted
// identifiers, and dollar quotes with an exact tag. A comment marker inside a
// string is literal, so it never hides the statements after it. Words inside
// strings stay visible for conservative detection of embedded SQL, and the body
// of a dollar-quoted string is inspected the same way. An unterminated
// construct is an error rather than silently swallowing the rest of the text.
fn words(text: &str) -> Result<Vec<&str>, &'static str> {
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let suffix = &bytes[index..];
        if suffix.starts_with(b"--") {
            index += suffix
                .iter()
                .position(|byte| *byte == b'\n')
                .unwrap_or(suffix.len());
        } else if suffix.starts_with(b"/*") {
            index += 2;
            let mut depth = 1;
            while index < bytes.len() && depth > 0 {
                if bytes[index..].starts_with(b"/*") {
                    depth += 1;
                    index += 2;
                } else if bytes[index..].starts_with(b"*/") {
                    depth -= 1;
                    index += 2;
                } else {
                    index += 1;
                }
            }
            if depth > 0 {
                return Err("unterminated SQL comment");
            }
        } else if bytes[index] == b'\'' {
            index += 1;
            loop {
                match bytes.get(index) {
                    None => return Err("unterminated SQL string"),
                    Some(b'\\') => index += 2,
                    Some(b'\'') if bytes.get(index + 1) == Some(&b'\'') => index += 2,
                    Some(b'\'') => {
                        index += 1;
                        break;
                    }
                    Some(_) => index += 1,
                }
            }
        } else if bytes[index] == b'"' {
            index += 1;
            loop {
                match bytes.get(index) {
                    None => return Err("unterminated quoted identifier"),
                    Some(b'"') if bytes.get(index + 1) == Some(&b'"') => index += 2,
                    Some(b'"') => {
                        index += 1;
                        break;
                    }
                    Some(_) => index += 1,
                }
            }
        } else if bytes[index] == b'$' {
            match dollar_delimiter(&text[index..]) {
                Some((opening, tag)) => {
                    let closing = format!("${tag}$");
                    let content = index + opening;
                    let Some(offset) = text[content..].find(&closing) else {
                        return Err("unterminated dollar-quoted string");
                    };
                    tokens.extend(
                        text[content..content + offset]
                            .split(|character: char| {
                                !(character.is_ascii_alphanumeric() || character == '_')
                            })
                            .filter(|word| !word.is_empty()),
                    );
                    index = content + offset + closing.len();
                }
                None => index += 1,
            }
        } else if bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_' {
            let start = index;
            while index < bytes.len()
                && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
            {
                index += 1;
            }
            tokens.push(&text[start..index]);
        } else {
            index += 1;
        }
    }
    Ok(tokens)
}

// A dollar-quoted string opens with `$$` or `$tag$`, where the tag is an
// identifier that does not start with a digit (`$1` is a parameter).
fn dollar_delimiter(text: &str) -> Option<(usize, &str)> {
    let bytes = text.as_bytes();
    let mut index = 1;
    while index < bytes.len() && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_') {
        index += 1;
    }
    if bytes.get(index) != Some(&b'$') {
        return None;
    }
    let tag = &text[1..index];
    if tag
        .as_bytes()
        .first()
        .is_some_and(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    Some((index + 1, tag))
}

fn table_write(tokens: &[&str]) -> bool {
    tokens.iter().enumerate().any(|(index, word)| {
        let offset = match *word {
            "update" | "truncate" | "copy" => 1,
            "insert" | "merge" if tokens.get(index + 1) == Some(&"into") => 2,
            "delete" if tokens.get(index + 1) == Some(&"from") => 2,
            _ => return false,
        };
        let Some(tail) = tokens.get(index + offset..) else {
            return false;
        };
        tail.iter()
            .copied()
            .find(|token| !matches!(*token, "only" | "public" | "table"))
            == Some(TABLE)
    })
}

// The reject side never decides what is a string and what is code. A literal that mentions
// the protected table is accepted only when its own raw text proves it read-only: it starts
// with SELECT or WITH and contains no write, DDL or procedural keyword anywhere. Quoting and
// comments cannot hide a writer from this check, and an unusual construct only fails closed.
const FORBIDDEN: &[&str] = &[
    "insert",
    "update",
    "delete",
    "merge",
    "truncate",
    "copy",
    "do",
    "call",
    "execute",
    "perform",
    "create",
    "alter",
    "drop",
    "grant",
    "revoke",
    "comment",
    "security",
    "rule",
    "trigger",
    "function",
    "procedure",
];

fn provably_read_only(literal: &str) -> bool {
    let trimmed = literal.trim_start();
    if !matches!(
        trimmed
            .split(|character: char| !character.is_ascii_alphanumeric())
            .find(|word| !word.is_empty()),
        Some("select" | "with")
    ) {
        return false;
    }
    !trimmed
        .split(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
        .filter(|word| !word.is_empty())
        .flat_map(|word| word.split('_'))
        .any(|word| FORBIDDEN.contains(&word))
}

fn sha256(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

// ADR 0026 A1 and A3. Scheduling and analytics also use the word "interviews"
// in routes and labels, so recognize the table in SQL rather than matching prose.
const INTERVIEW_FILES: &[&str] = &[
    "crates/ats-core/src/interviews/transcripts.rs",
    "crates/ats-core/src/interviews/synthesis/mod.rs",
    "crates/ats-core/src/interviews/synthesis/worker.rs",
    "crates/ats-core/src/interviews/privacy.rs",
    "crates/ats-core/src/interviews/export_link.rs",
    "crates/ats-core/src/interviews/recording.rs",
    "crates/ats-core/src/interviews/room.rs",
    "crates/ats-core/src/interviews/room/attempts.rs",
    "crates/ats-core/src/interviews/room/attachment.rs",
    "crates/ats-core/src/interviews/room/finish.rs",
    "crates/ats-core/src/interviews/room/planning.rs",
    "crates/ats-core/src/interviews/room/link.rs",
    "crates/ats-core/src/interviews/room/revoke.rs",
    "crates/ats-core/src/interviews/room/staff.rs",
    "crates/ats-core/src/interviews/room/turns.rs",
    "crates/ats-core/src/repo/object_deletions.rs",
    "crates/ats-core/tests/interviews.rs",
    "crates/ats-core/tests/tenancy.rs",
    "crates/ats-core/tests/llm_pg_usage.rs",
    "crates/ats-api/tests/interview_recordings.rs",
    "crates/ats-api/tests/interview_room.rs",
    "crates/ats-ee/tests/interview_room.rs",
    "crates/ats-ee/tests/interview_room/turns.rs",
    "crates/ats-api/tests/isolation/switches.rs",
    "crates/ats-api/tests/isolation/operations.rs",
    "migrations/20270102001500_interviews.sql",
    "migrations/20270102002300_interview_syntheses.sql",
    "migrations/20270102002500_interview_room.sql",
    "migrations/20270102002600_interview_opt_out_notice.sql",
    "migrations/20270102003200_interview_attempt_recording_digest.sql",
];

fn interview_table(sql: &str) -> bool {
    if !sql.contains("interview") {
        return false;
    }
    let tokens = words(sql).unwrap_or_else(|_| {
        sql.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .collect()
    });
    tokens.iter().any(|word| {
        matches!(
            *word,
            "interview_transcript_segments"
                | "interview_turns"
                | "interview_attempts"
                | "interview_pending_uploads"
                | "interview_syntheses"
        )
    }) || tokens.windows(2).any(|pair| {
        pair[1] == "interviews"
            && matches!(
                pair[0],
                "from"
                    | "join"
                    | "update"
                    | "into"
                    | "table"
                    | "references"
                    | "truncate"
                    | "public"
            )
    }) || (tokens.contains(&"interviews") && tokens.contains(&"select"))
}

struct InterviewCalls<'a> {
    path: &'a str,
    errors: &'a mut Vec<&'static str>,
}

impl InterviewCalls<'_> {
    fn reviewed_lookup(&self, receiver: &Expr) -> bool {
        match (self.path, receiver) {
            (
                "crates/ats-api/src/routes/interviews/media.rs"
                | "crates/ats-api/src/routes/interviews/room.rs",
                Expr::MethodCall(call),
            ) => {
                call.method == "headers"
                    && call.args.is_empty()
                    && matches!(&*call.receiver, Expr::Path(path) if path.path.is_ident("request"))
            }
            ("crates/ats-core/src/interviews/room/consent.rs", Expr::Field(field)) => {
                matches!(field.member, syn::Member::Named(ref name) if name == "notices")
                    && matches!(&*field.base, Expr::Field(profile)
                        if matches!(profile.member, syn::Member::Named(ref name) if name == "profile")
                            && matches!(&*profile.base, Expr::Path(path) if path.path.is_ident("context")))
            }
            ("crates/ats-core/src/interviews/webvtt.rs", Expr::Path(path)) => {
                path.path.is_ident("entry") || path.path.is_ident("cues")
            }
            ("crates/ats-core/src/interviews/synthesis/validation.rs", Expr::Path(path)) => {
                path.path.is_ident("segments")
            }
            ("crates/ats-core/src/interviews/export_link.rs", Expr::Path(path)) => {
                path.path.is_ident("files")
            }
            _ => false,
        }
    }

    fn check(&mut self, method: &syn::Ident, receiver: Option<&Expr>) {
        match method.to_string().as_str() {
            "complete"
            | "complete_tracked"
            | "meter_completion"
            | "embed"
            | "embed_for_candidate"
            | "transcribe_for_candidate"
            | "embedding_support" => self.errors.push("unreviewed interview gateway method"),
            "complete_for_candidate"
                if !self.path.starts_with("crates/ats-core/src/interviews/") =>
            {
                self.errors
                    .push("gateway completion outside core interviews")
            }
            "get_range" if self.path != "crates/ats-api/src/routes/interviews/media.rs" => {
                self.errors.push("recording range outside playback")
            }
            "head" => self.errors.push("unreviewed recording read"),
            "get" if !receiver.is_some_and(|expr| self.reviewed_lookup(expr)) => {
                self.errors.push("unreviewed recording read")
            }
            _ => {}
        }
    }
}

impl<'ast> Visit<'ast> for InterviewCalls<'_> {
    fn visit_expr_method_call(&mut self, expression: &'ast syn::ExprMethodCall) {
        self.check(&expression.method, Some(&expression.receiver));
        visit::visit_expr_method_call(self, expression);
    }

    fn visit_expr_path(&mut self, expression: &'ast syn::ExprPath) {
        if let Some(method) = expression.path.segments.last()
            && (expression.path.segments.len() > 1 || expression.qself.is_some())
        {
            let path = &expression.path;
            if method.ident == "get" && expression.qself.is_none() {
                let names: Vec<_> = path
                    .segments
                    .iter()
                    .map(|part| part.ident.to_string())
                    .collect();
                let allowed = matches!(
                    (self.path, names.join("::").as_str()),
                    (
                        "crates/ats-api/src/routes/interviews.rs",
                        "transcripts::get"
                    ) | (
                        "crates/ats-core/src/interviews/transcripts.rs",
                        "repo::users::get" | "repo::candidates::get"
                    ) | (
                        "crates/ats-core/src/interviews/recording.rs",
                        "repo::candidates::get"
                    ) | (
                        "crates/ats-core/src/interviews/privacy.rs",
                        "repo::privacy_consents::get"
                    ) | (
                        "crates/ats-core/src/interviews/room/consent.rs",
                        "repo::jobs::get"
                    ) | (
                        "crates/ats-core/src/interviews/room/staff.rs",
                        "repo::business_units::get"
                            | "repo::users::get"
                            | "repo::jobs::get"
                            | "transcripts::get"
                    ) | (
                        "crates/ats-core/src/interviews/synthesis/mod.rs",
                        "crate::scorecards::templates::get"
                    )
                );
                if allowed {
                    return;
                }
            }
            self.check(&method.ident, None);
        }
        visit::visit_expr_path(self, expression);
    }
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
    let mut errors = Vec::new();
    if path.ends_with(".rs")
        && (path.starts_with("crates/ats-core/src/interviews/")
            || path.starts_with("crates/ats-api/src/routes/interviews"))
    {
        if forbidden_decision(source) || strings.literals.iter().any(|sql| forbidden_decision(sql))
        {
            errors.push("interview module can change an application decision");
        }
        let mut calls = InterviewCalls {
            path,
            errors: &mut errors,
        };
        calls.visit_file(&syn::parse_file(source).unwrap());
    }
    if path != "crates/ats-core/tests/scorecard_source_guard.rs"
        && (path.ends_with(".rs") || path.ends_with(".sql"))
    {
        if !INTERVIEW_FILES.contains(&path)
            && strings.literals.iter().any(|sql| interview_table(sql))
        {
            errors.push("interview table outside reviewed files");
        }
        if (path.contains("/src/interviews/")
            || strings.literals.iter().any(|sql| interview_table(sql)))
            && strings
                .literals
                .iter()
                .any(|sql| sql.contains("to_tsquery") || sql.contains("plainto_tsquery"))
        {
            errors.push("PostgreSQL parser instead of interview word splitting");
        }
    }
    if !references || FIXTURES.contains(&path) {
        return errors;
    }
    if path.starts_with("migrations/") {
        let tokens = match words(&source_lower) {
            Ok(tokens) => tokens,
            Err(problem) => {
                errors.push(problem);
                return errors;
            }
        };
        if path != MIGRATION {
            errors.push(UNREVIEWED_MIGRATION);
            return errors;
        }
        if sha256(source) != MIGRATION_SHA256 {
            errors.push(CHANGED_MIGRATION);
        }
        // Defense in depth on the pinned content itself.
        if tokens.contains(&"rename") {
            errors.push("renaming content tables or their columns");
        }
        if tokens.contains(&"create")
            && tokens
                .iter()
                .any(|word| matches!(*word, "view" | "rule" | "function" | "trigger"))
        {
            errors.push("content-access migration object");
        }
        if table_write(&tokens) {
            errors.push("content table write outside reviewed writers");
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
        let approved = path == STATUS
            && APPROVED_STATUS_SQL
                .iter()
                .any(|statement| statement.to_ascii_lowercase() == *literal);
        if path == STATUS && !approved {
            errors.push("content or whole-row projection in status repository");
        }
        if !approved && !WRITERS.contains(&path) && !provably_read_only(literal) {
            errors.push("content table write outside reviewed writers");
        }
    }
    if path == STATUS && !strings.constructed.is_empty() {
        errors.push("constructed column list in status repository");
    } else if strings.constructed.iter().any(|sql| sql.contains(TABLE)) {
        errors.push("constructed content query in visibility boundary");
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
            r#"const Q: &str = "SELECT s FROM scorecard_submissions s";"#,
            "content or whole-row projection in status repository",
        ),
        (
            STATUS,
            r#"const Q: &str = "SELECT json_agg(s) FROM scorecard_submissions s";"#,
            "content or whole-row projection in status repository",
        ),
        (
            STATUS,
            r#"fn q() { let _q = "SELECT ".to_owned() + "ratings" + " FROM scorecard_submissions"; }"#,
            "constructed column list in status repository",
        ),
        (
            "crates/ats-core/src/scorecards/visibility/mod.rs",
            r#"fn q() { let _q = format!("SELECT {} FROM scorecard_submissions", "ratings"); }"#,
            "constructed content query in visibility boundary",
        ),
        (
            "migrations/20261228000000_write.sql",
            "UPDATE scorecard_submissions SET status = 'submitted';",
            UNREVIEWED_MIGRATION,
        ),
        (
            "migrations/20261228000000_delete.sql",
            "DELETE FROM /* expired requests */ scorecard_submissions WHERE status = 'requested';",
            UNREVIEWED_MIGRATION,
        ),
        (
            "migrations/20261228000000_update.sql",
            "UPDATE /* backfill /* nested comment */ still comment */ scorecard_submissions SET status = 'submitted';",
            UNREVIEWED_MIGRATION,
        ),
        (
            "migrations/20261228000000_insert.sql",
            "INSERT /* backfill */ INTO -- target table\n public.scorecard_submissions DEFAULT VALUES;",
            UNREVIEWED_MIGRATION,
        ),
        (
            "migrations/20261228000000_truncate.sql",
            "TRUNCATE /* remove rows */ TABLE scorecard_submissions;",
            UNREVIEWED_MIGRATION,
        ),
        (
            "crates/ats-api/src/leak.rs",
            r#"const Q: &str = "SELECT notes FROM scorecard\x5fsubmissions";"#,
            "content table reference outside the visibility boundary",
        ),
        (
            "crates/ats-api/src/leak.rs",
            r#"const Q: &str = "SELECT notes FROM scorecard_\
                submissions";"#,
            "content table reference outside the visibility boundary",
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
            UNREVIEWED_MIGRATION,
        ),
        (
            "migrations/20261228000000_rule.sql",
            "CREATE RULE hidden AS ON INSERT TO scorecard_submissions DO NOTHING;",
            UNREVIEWED_MIGRATION,
        ),
        (
            "migrations/20261228000000_rename.sql",
            "ALTER TABLE scorecard_submissions RENAME COLUMN notes TO memo;",
            UNREVIEWED_MIGRATION,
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
        (
            "migrations/20261228000000_dollar.sql",
            "SELECT $$/*$$; DELETE FROM scorecard_submissions WHERE status = 'requested';",
            UNREVIEWED_MIGRATION,
        ),
        (
            "migrations/20261228000000_tagged_dollar.sql",
            "SELECT $tag$/*$tag$; DELETE FROM scorecard_submissions WHERE status = 'requested';",
            UNREVIEWED_MIGRATION,
        ),
        (
            "migrations/20261228000000_escape.sql",
            "SELECT E'\\' /*'; DELETE FROM scorecard_submissions WHERE status = 'requested';",
            UNREVIEWED_MIGRATION,
        ),
        (
            "migrations/20261228000000_doubled.sql",
            "SELECT 'it''s /*'; DELETE FROM scorecard_submissions WHERE status = 'requested';",
            UNREVIEWED_MIGRATION,
        ),
        (
            "migrations/20261228000000_identifier.sql",
            "SELECT \"/*\"; DELETE FROM scorecard_submissions WHERE status = 'requested';",
            UNREVIEWED_MIGRATION,
        ),
        (
            "migrations/20261228000000_procedure.sql",
            "DO $$ BEGIN DELETE FROM scorecard_submissions; END $$;",
            UNREVIEWED_MIGRATION,
        ),
        (
            "migrations/20261228000000_open_comment.sql",
            "SELECT /* ; DELETE FROM scorecard_submissions;",
            "unterminated SQL comment",
        ),
        (
            "migrations/20261228000000_open_string.sql",
            "SELECT '; DELETE FROM scorecard_submissions;",
            "unterminated SQL string",
        ),
        (
            "migrations/20261228000000_open_identifier.sql",
            "SELECT \"; DELETE FROM scorecard_submissions;",
            "unterminated quoted identifier",
        ),
        (
            "migrations/20261228000000_open_dollar.sql",
            "SELECT $tag$; DELETE FROM scorecard_submissions;",
            "unterminated dollar-quoted string",
        ),
        // Only the pinned content of the reviewed migration is accepted.
        (
            MIGRATION,
            "DELETE FROM scorecard_submissions;",
            CHANGED_MIGRATION,
        ),
        // The reject side never depends on the lexer: every other migration that mentions
        // the protected table fails closed, whatever quoting or comments surround it.
        (
            "migrations/20261228000000_plain_string.sql",
            r"SELECT '\'; DELETE FROM scorecard_submissions; --'",
            UNREVIEWED_MIGRATION,
        ),
        (
            "migrations/20261228000000_e_string.sql",
            r"SELECT E'\\'; DELETE FROM scorecard_submissions; --'",
            UNREVIEWED_MIGRATION,
        ),
        (
            "migrations/20261228000000_u_string.sql",
            r"SELECT U&'d!0061t'; DELETE FROM scorecard_submissions;",
            UNREVIEWED_MIGRATION,
        ),
        (
            "migrations/20261228000000_bit_string.sql",
            r"SELECT B'1010', X'1f'; DELETE FROM scorecard_submissions;",
            UNREVIEWED_MIGRATION,
        ),
        (
            "migrations/20261228000000_function_body.sql",
            r"CREATE FUNCTION hidden() RETURNS void AS 'DELETE FROM scorecard_submissions;' LANGUAGE sql;",
            UNREVIEWED_MIGRATION,
        ),
        // The same bypasses as Rust literals in the visibility boundary.
        (
            "crates/ats-core/src/scorecards/visibility/mod.rs",
            r#"const Q: &str = "SELECT '\'; DELETE FROM scorecard_submissions; --'";"#,
            "content table write outside reviewed writers",
        ),
        (
            "crates/ats-core/src/scorecards/visibility/mod.rs",
            r#"const Q: &str = "SELECT E'\\'; DELETE FROM scorecard_submissions; --'";"#,
            "content table write outside reviewed writers",
        ),
        (
            "crates/ats-core/src/scorecards/visibility/mod.rs",
            r#"const Q: &str = "SELECT U&'d!0061t'; DELETE FROM scorecard_submissions;";"#,
            "content table write outside reviewed writers",
        ),
        (
            "crates/ats-core/src/scorecards/visibility/mod.rs",
            r#"const Q: &str = "SELECT B'1010', X'1f'; DELETE FROM scorecard_submissions;";"#,
            "content table write outside reviewed writers",
        ),
        (
            "crates/ats-core/src/scorecards/visibility/mod.rs",
            r#"const Q: &str = "SELECT $fn$/*$fn$; DELETE FROM scorecard_submissions;";"#,
            "content table write outside reviewed writers",
        ),
        (
            "crates/ats-core/src/scorecards/visibility/mod.rs",
            r#"const Q: &str = "SELECT 1 /* outer /* inner */ still outer */; DELETE FROM scorecard_submissions;";"#,
            "content table write outside reviewed writers",
        ),
        (
            "crates/ats-core/src/scorecards/visibility/mod.rs",
            r#"const Q: &str = "CREATE FUNCTION f() RETURNS void AS 'DELETE FROM scorecard_submissions;' LANGUAGE sql;";"#,
            "content table write outside reviewed writers",
        ),
    ] {
        assert!(
            inspect(path, fixture).contains(&expected),
            "fixture escaped: {fixture}"
        );
    }
    for statement in APPROVED_STATUS_SQL {
        let source = format!("const Q: &str = {statement:?};");
        assert!(inspect(STATUS, &source).is_empty());
    }
}

#[test]
fn interview_source_guard_rejects_gateway_and_recording_bypasses() {
    for file in [
        "crates/ats-core/src/interviews/search.rs",
        "crates/ats-api/src/routes/interviews.rs",
        "crates/ats-api/src/routes/interviews/room.rs",
        "crates/ats-core/src/interviews/room/consent.rs",
        "crates/ats-core/src/interviews/room/staff.rs",
        "crates/ats-core/src/interviews/webvtt.rs",
        "crates/ats-core/src/interviews/export_link.rs",
    ] {
        for call in [
            "gateway.complete(input)",
            "gateway.complete_tracked(input)",
            "gateway.meter_completion(ctx, request, id)",
            "LlmGateway::meter_completion(&gateway, ctx, request, id)",
            "objects.get(&key)",
            "self.storage.get(&key)",
            "storage().get(&key)",
            "objects.head(&key)",
            "ObjectStore::get(&objects, &key)",
            "<Store as ObjectStore>::head(&objects, &key)",
            "ObjectStore::get_range(&objects, &key, 0, 1)",
            "gateway.embed_for_candidate(input)",
            "gateway.embed(input)",
            "gateway.transcribe_for_candidate(input)",
            "store.get_range(key, 0, 1)",
            "store.get(key)",
            "store.head(key)",
            "move_stage()",
        ] {
            let source = format!("fn bypass() {{ {call}; }}");
            assert!(!inspect(file, &source).is_empty(), "{file}: {call}");
        }
    }
}

#[test]
fn interview_source_guard_rejects_unreviewed_readers_and_database_parsers() {
    let outside = "crates/ats-core/src/other.rs";
    for table in [
        "interviews",
        "interview_transcript_segments",
        "interview_attempts",
        "interview_turns",
        "interview_pending_uploads",
        "interview_syntheses",
    ] {
        let source = format!(r#"fn read() {{ sqlx::query!("SELECT * FROM {table}"); }}"#);
        assert!(!inspect(outside, &source).is_empty(), "{table}");
    }
    for parser in ["to_tsquery", "plainto_tsquery"] {
        let source = format!(r#"fn read() {{ sqlx::query!("SELECT {parser}('simple', $1)"); }}"#);
        assert!(
            !inspect("crates/ats-core/src/interviews/search.rs", &source).is_empty(),
            "{parser}"
        );
    }
}

// ADR 0026 A3 and §6.8. The only application access needed for writes
// is a row lock. Keep this check over the modules, including future slices.
fn forbidden_decision(source: &str) -> bool {
    let words = source
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>();
    words.iter().any(|word| {
        matches!(
            word.as_str(),
            "move_stage"
                | "move_stage_audited"
                | "move_stage_with"
                | "move_rows"
                | "move_to"
                | "append_transition"
                | "append_transitions"
                | "stage_automation_runs"
                | "application_fit_evaluations"
        )
    }) || words.windows(2).any(|pair| {
        matches!(pair[0].as_str(), "update" | "into" | "from" | "truncate")
            && pair[1] == "scorecard_submissions"
            && (pair[0] != "from" || words.iter().any(|word| word == "delete"))
    })
}

#[test]
fn interview_modules_cannot_decide_an_application() {
    for fixture in [
        "move_stage()",
        "move_stage_audited()",
        "move_stage_with()",
        "move_rows()",
        "move_to()",
        "append_transition()",
        "append_transitions()",
        "SELECT * FROM stage_automation_runs",
        "INSERT INTO scorecard_submissions",
        "UPDATE scorecard_submissions",
        "DELETE FROM scorecard_submissions",
        "SELECT * FROM application_fit_evaluations",
    ] {
        assert!(forbidden_decision(fixture), "{fixture}");
    }
    assert!(!forbidden_decision("SELECT id FROM scorecard_submissions"));
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/interviews");
    let mut paths = vec![root];
    while let Some(path) = paths.pop() {
        if path.is_dir() {
            paths.extend(
                std::fs::read_dir(path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            assert!(
                !forbidden_decision(&std::fs::read_to_string(&path).unwrap()),
                "{}",
                path.display()
            );
        }
    }
}
