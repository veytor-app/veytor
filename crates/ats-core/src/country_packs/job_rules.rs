//! The legal guardrail's rules as each pack states them (job requisitions spec §6.2, §6.3; ADR
//! 0005 §4): the file format, its parser, the pay transparency rule, and `rules_version`.
//!
//! Each pack's directory holds, compiled in with `include_str!`:
//!
//! - `job_rules.tsv`: `rule_id`, `severity`, `category`, `legal_reference`, and an optional
//!   `scope` (`all` or `knockout_question`; absent or empty is `all`), one rule per line;
//! - `job_phrases.<language>.tsv`: `rule_id`, `phrase`, one phrase per line; a phrase takes the
//!   scope of its rule;
//! - `job_vectors.<language>.tsv`: `expected` (a `rule_id`, or `none`), `text`, and an optional
//!   `field` (`text` or `knockout_question`; absent or empty is `text`): the test vectors, which
//!   never change `rules_version`.
//!
//! Lines starting with `#` are comments; every file starts with one naming its source and date.
//! The `generic` pack's rules are the baseline every pack includes. The rules themselves, and any
//! text in a language other than English, live only in the packs' directories (REL-06).

use std::collections::{BTreeSet, HashMap};
use std::fmt;

use sha2::{Digest, Sha256};

use super::{CountryPack, PackId};
use crate::jobs::JobLanguage;
use crate::jobs::guardrail::matcher::{self, MATCHER_VERSION, MIXED_SCRIPT_WILDCARD, PhraseToken};

/// The text of one committed file of a pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuleFile {
    /// The file name in the pack's directory, such as `job_rules.tsv`.
    pub name: &'static str,
    pub text: &'static str,
}

/// The guardrail files of one pack.
#[derive(Debug, Clone, Copy)]
pub struct JobRuleFiles {
    /// `job_rules.tsv`.
    pub rules: RuleFile,
    /// `job_phrases.<language>.tsv`, one per language the pack has phrases for.
    pub phrases: &'static [(JobLanguage, RuleFile)],
    /// `job_vectors.<language>.tsv`, one per language the pack has vectors for.
    pub vectors: &'static [(JobLanguage, RuleFile)],
    /// Other files the pack's rules read, such as the `us` pack's list of states with a pay
    /// transparency law. They count in `rules_version` like the rule and phrase files.
    pub data: &'static [RuleFile],
}

impl JobRuleFiles {
    /// Every file that counts in `rules_version`: the rules, the phrases, and the data, in name
    /// order. Never the vectors.
    pub fn versioned(&self) -> Vec<RuleFile> {
        let mut files: Vec<RuleFile> = std::iter::once(self.rules)
            .chain(self.phrases.iter().map(|(_, file)| *file))
            .chain(self.data.iter().copied())
            .collect();
        files.sort_by_key(|file| file.name);
        files
    }
}

macro_rules! closed_set {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident = $text:literal,)* }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum $name {
            $($(#[$vmeta])* $variant,)*
        }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant,)*];

            /// The name used in the files and the API.
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text,)*
                }
            }

            /// The value named `value` exactly, or `None`.
            pub fn parse(value: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|v| v.as_str() == value)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

closed_set! {
    /// How serious a finding is. A `Block` finding stops submission and approval.
    Severity {
        Block = "block",
        Warn = "warn",
    }
}

closed_set! {
    /// What a rule protects (spec §6.3).
    RuleCategory {
        Age = "age",
        SexOrGender = "sex_or_gender",
        PregnancyOrFamily = "pregnancy_or_family",
        MaritalStatus = "marital_status",
        RaceOrColor = "race_or_color",
        NationalOriginOrCitizenship = "national_origin_or_citizenship",
        Religion = "religion",
        Disability = "disability",
        SexualOrientation = "sexual_orientation",
        Appearance = "appearance",
        Pay = "pay",
        Location = "location",
    }
}

closed_set! {
    /// Which fields a rule checks (ADR 0005 §6).
    RuleScope {
        /// Every checked text, knockout questions included.
        All = "all",
        /// Only each knockout question's `question`: a knockout rule.
        KnockoutQuestion = "knockout_question",
    }
}

closed_set! {
    /// How a test vector is checked (ADR 0005 §6).
    VectorField {
        /// As free text, such as a description.
        Text = "text",
        /// As the `question` of a knockout question of an otherwise empty job.
        KnockoutQuestion = "knockout_question",
    }
}

/// The kind of a checked field of a job: what decides which rules run on it (ADR 0005 §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    /// The title, the description, a criterion, the city.
    Text,
    /// A knockout question's `question`.
    KnockoutQuestion,
}

impl RuleScope {
    /// Whether a rule of this scope runs on a field of `kind`.
    pub fn applies_to(self, kind: FieldKind) -> bool {
        match self {
            Self::All => true,
            Self::KnockoutQuestion => kind == FieldKind::KnockoutQuestion,
        }
    }
}

impl VectorField {
    /// The kind of field the vector is checked as.
    pub fn kind(self) -> FieldKind {
        match self {
            Self::Text => FieldKind::Text,
            Self::KnockoutQuestion => FieldKind::KnockoutQuestion,
        }
    }
}

/// One rule of a pack's `job_rules.tsv`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobRule {
    /// Stable, such as `us.citizenship.requirement`.
    pub id: &'static str,
    pub severity: Severity,
    pub category: RuleCategory,
    /// The law the rule follows, such as `ADEA, 29 U.S.C. § 623(e)`.
    pub legal_reference: &'static str,
    /// The fields the rule checks.
    pub scope: RuleScope,
}

/// One phrase of a pack, parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Phrase {
    pub rule_id: &'static str,
    /// At least one token, at least one of them a word, and a `{end}` token (ADR 0005 §7)
    /// only as the last token.
    pub tokens: Vec<PhraseToken>,
}

/// One test vector of a pack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vector {
    /// The rule whose finding the text must produce, or `None` when it must produce none.
    pub expected: Option<&'static str>,
    /// The text, with its escapes resolved ([`unescape_vector`]).
    pub text: String,
    /// How the text is checked.
    pub field: VectorField,
}

/// A pack's phrases in one language, indexed by their first token.
#[derive(Debug)]
struct LanguagePhrases {
    language: JobLanguage,
    phrases: Vec<Phrase>,
    /// The phrases whose first token is a word, by that word.
    by_first_word: HashMap<String, Vec<usize>>,
    /// The phrases whose first token is `{number}`.
    number_first: Vec<usize>,
}

/// A pack's parsed guardrail rules.
#[derive(Debug)]
pub struct PackJobRules {
    pub pack: PackId,
    pub rules: Vec<JobRule>,
    phrases: Vec<LanguagePhrases>,
}

impl PackJobRules {
    fn language(&self, language: JobLanguage) -> Option<&LanguagePhrases> {
        self.phrases.iter().find(|l| l.language == language)
    }

    /// The pack's phrases in `language`, in file order; empty when it has none.
    pub fn phrases(&self, language: JobLanguage) -> &[Phrase] {
        self.language(language).map_or(&[], |l| &l.phrases)
    }

    /// The phrases in `language` whose first token may match `word`: those that start with it,
    /// those whose first word agrees with it on every letter but where it holds
    /// [`MIXED_SCRIPT_WILDCARD`] (the same length, and every other letter equal), and, when
    /// `{number}` matches `word` ([`PhraseToken::Number`]), those that start with `{number}`.
    /// In file order.
    pub fn phrases_starting_with<'a>(
        &'a self,
        language: JobLanguage,
        word: &str,
    ) -> impl Iterator<Item = &'a Phrase> + 'a {
        let mut indices: Vec<usize> = Vec::new();
        if let Some(l) = self.language(language) {
            indices.extend(l.by_first_word.get(word).into_iter().flatten());
            if word.contains(MIXED_SCRIPT_WILDCARD) {
                for (first, candidates) in &l.by_first_word {
                    if first.chars().count() == word.chars().count()
                        && first
                            .chars()
                            .zip(word.chars())
                            .all(|(want, got)| want == got || got == MIXED_SCRIPT_WILDCARD)
                    {
                        indices.extend(candidates);
                    }
                }
            }
            if PhraseToken::Number.matches(word) {
                indices.extend(&l.number_first);
            }
            indices.sort_unstable();
            indices.dedup();
        }
        indices
            .into_iter()
            .filter_map(move |index| self.language(language).map(|l| &l.phrases[index]))
    }

    /// The pack's rule named `id`.
    pub fn rule(&self, id: &str) -> Option<&JobRule> {
        self.rules.iter().find(|rule| rule.id == id)
    }
}

/// The data lines of a committed file: without comments and blank lines, each split on tabs.
pub(crate) fn data_lines(file: RuleFile) -> impl Iterator<Item = Vec<&'static str>> {
    file.text
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .map(|line| line.split('\t').collect())
}

/// Parses `files` of `pack`. `baseline` is the generic pack's rules, which a phrase of another
/// pack may also name; `None` when parsing the baseline itself. Panics on a malformed file: a
/// line with the wrong number of columns, a duplicate `rule_id` (also across the pack and the
/// baseline), an unknown severity, category or scope, an empty legal reference, a phrase whose
/// `rule_id` is in neither the pack nor the baseline, a phrase without a word, a phrase whose
/// `{end}` is not its last token, appears twice, or is its only token, a file that does not
/// start with a header comment, or a language listed twice. The unit tests parse every pack,
/// so a broken file cannot pass the gate.
pub fn parse(pack: PackId, files: &JobRuleFiles, baseline: Option<&PackJobRules>) -> PackJobRules {
    for file in std::iter::once(&files.rules)
        .chain(files.phrases.iter().map(|(_, file)| file))
        .chain(files.vectors.iter().map(|(_, file)| file))
        .chain(files.data)
    {
        assert!(
            file.text.starts_with("# "),
            "{pack}/{}: the file must start with a header comment naming its source and date",
            file.name
        );
    }
    let mut ids = BTreeSet::new();
    let rules: Vec<JobRule> = data_lines(files.rules)
        .map(|columns| {
            let (id, severity, category, legal_reference, scope) = match columns[..] {
                [id, severity, category, legal_reference] => {
                    (id, severity, category, legal_reference, "")
                }
                [id, severity, category, legal_reference, scope] => {
                    (id, severity, category, legal_reference, scope)
                }
                _ => panic!("{pack}/{}: malformed line {columns:?}", files.rules.name),
            };
            assert!(
                is_rule_id(id),
                "{pack}/{}: malformed rule ID {id:?}",
                files.rules.name
            );
            assert!(
                ids.insert(id) && baseline.is_none_or(|b| b.rule(id).is_none()),
                "{pack}/{}: rule {id} is listed twice",
                files.rules.name
            );
            JobRule {
                id,
                severity: Severity::parse(severity).unwrap_or_else(|| {
                    panic!("{pack}/{}: unknown severity in {id}", files.rules.name)
                }),
                category: RuleCategory::parse(category).unwrap_or_else(|| {
                    panic!("{pack}/{}: unknown category in {id}", files.rules.name)
                }),
                legal_reference: {
                    assert!(
                        !legal_reference.trim().is_empty(),
                        "{pack}/{}: {id} has no legal reference",
                        files.rules.name
                    );
                    legal_reference
                },
                scope: optional_column(scope, RuleScope::All, RuleScope::parse).unwrap_or_else(
                    || panic!("{pack}/{}: unknown scope in {id}", files.rules.name),
                ),
            }
        })
        .collect();
    let known = |id: &str| ids.contains(id) || baseline.is_some_and(|b| b.rule(id).is_some());
    let mut phrases = Vec::new();
    for &(language, file) in files.phrases {
        assert!(
            phrases
                .iter()
                .all(|l: &LanguagePhrases| l.language != language),
            "{pack}: two phrase files for {language}"
        );
        let parsed: Vec<Phrase> = data_lines(file)
            .map(|columns| {
                let [rule_id, phrase] = columns[..] else {
                    panic!("{pack}/{}: malformed line {columns:?}", file.name);
                };
                assert!(
                    known(rule_id),
                    "{pack}/{}: phrase of unknown rule {rule_id}",
                    file.name
                );
                let tokens = matcher::phrase_tokens(phrase);
                // ADR 0005 section 7: `{end}` is the last token, at most once, and never alone.
                let ends = tokens
                    .iter()
                    .filter(|t| matches!(t, PhraseToken::End))
                    .count();
                assert!(
                    !(tokens.len() == 1 && ends == 1),
                    "{pack}/{}: a phrase of {rule_id} has {{end}}, and it is the only token",
                    file.name
                );
                assert!(
                    ends <= 1,
                    "{pack}/{}: a phrase of {rule_id} uses {{end}} twice",
                    file.name
                );
                assert!(
                    ends == 0 || matches!(tokens.last(), Some(PhraseToken::End)),
                    "{pack}/{}: a phrase of {rule_id} has {{end}} that is not the last token",
                    file.name
                );
                assert!(
                    tokens.iter().any(|t| matches!(t, PhraseToken::Word(_))),
                    "{pack}/{}: a phrase of {rule_id} has no word",
                    file.name
                );
                Phrase { rule_id, tokens }
            })
            .collect();
        let mut by_first_word: HashMap<String, Vec<usize>> = HashMap::new();
        let mut number_first = Vec::new();
        for (index, phrase) in parsed.iter().enumerate() {
            match &phrase.tokens[0] {
                PhraseToken::Word(word) => {
                    by_first_word.entry(word.clone()).or_default().push(index)
                }
                PhraseToken::Number => number_first.push(index),
                // The loader above refuses a phrase that starts with `{end}`.
                PhraseToken::End => {}
            }
        }
        phrases.push(LanguagePhrases {
            language,
            phrases: parsed,
            by_first_word,
            number_first,
        });
    }
    PackJobRules {
        pack,
        rules,
        phrases,
    }
}

/// Resolves the escapes of a vector's text: `\u{<hex>}` is that code point and `\\` a
/// backslash, so a vector can hold a character that does not show, such as a soft hyphen,
/// without writing it raw. Panics on any other backslash, on a bad code point, and on a raw
/// control or default-ignorable character.
pub fn unescape_vector(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        assert!(
            !c.is_control() && !matcher::is_default_ignorable(c),
            "vector {text:?}: write {c:?} as an escape"
        );
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('u') => {
                assert_eq!(chars.next(), Some('{'), "vector {text:?}: bad escape");
                let mut hex = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(c) if c.is_ascii_hexdigit() && hex.len() < 6 => hex.push(c),
                        _ => panic!("vector {text:?}: bad escape \\u{{{hex}"),
                    }
                }
                let decoded = u32::from_str_radix(&hex, 16)
                    .ok()
                    .and_then(char::from_u32)
                    .unwrap_or_else(|| panic!("vector {text:?}: bad escape \\u{{{hex}}}"));
                out.push(decoded);
            }
            other => panic!("vector {text:?}: bad escape \\{other:?}"),
        }
    }
    out
}

/// The value of an optional column: `default` when it is empty, the parsed value otherwise, or
/// `None` when it names no value.
fn optional_column<T>(value: &str, default: T, parse: impl Fn(&str) -> Option<T>) -> Option<T> {
    if value.is_empty() {
        Some(default)
    } else {
        parse(value)
    }
}

/// The vectors of `files` in `language`; empty when the pack has none. Panics on a malformed
/// line, a bad escape ([`unescape_vector`]), an unknown field, or an expected rule that is in
/// neither the pack nor the baseline.
pub fn vectors(
    files: &JobRuleFiles,
    language: JobLanguage,
    rules: &PackJobRules,
    baseline: &PackJobRules,
) -> Vec<Vector> {
    let Some(&(_, file)) = files.vectors.iter().find(|(l, _)| *l == language) else {
        return Vec::new();
    };
    data_lines(file)
        .map(|columns| {
            let (expected, text, field) = match columns[..] {
                [expected, text] => (expected, text, ""),
                [expected, text, field] => (expected, text, field),
                _ => panic!("{}/{}: malformed line {columns:?}", rules.pack, file.name),
            };
            let field = optional_column(field, VectorField::Text, VectorField::parse)
                .unwrap_or_else(|| panic!("{}/{}: unknown field {field:?}", rules.pack, file.name));
            let expected = (expected != "none").then_some(expected);
            if let Some(id) = expected {
                assert!(
                    rules.rule(id).is_some() || baseline.rule(id).is_some(),
                    "{}/{}: vector of unknown rule {id}",
                    rules.pack,
                    file.name
                );
            }
            Vector {
                expected,
                text: unescape_vector(text),
                field,
            }
        })
        .collect()
}

/// A rule ID: dot-separated segments of lowercase ASCII letters, digits, and underscores.
fn is_rule_id(id: &str) -> bool {
    id.split('.').count() >= 2
        && id.split('.').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        })
}

/// `rules_version` over the versioned files of `packs`, in the given order (ADR 0005 §4): `jr1-`
/// and the first 16 hexadecimal characters of a SHA-256 over the matcher's version, then for
/// each pack and each of its rule, phrase and data files in name order, the file name, a zero
/// byte, the file length as 8 bytes big-endian, and the file's bytes.
pub fn rules_version_of(packs: &[JobRuleFiles]) -> String {
    rules_version_with(MATCHER_VERSION, packs)
}

/// [`rules_version_of`] with another matcher version.
fn rules_version_with(matcher_version: u32, packs: &[JobRuleFiles]) -> String {
    let mut hash = Sha256::new();
    hash.update(matcher_version.to_be_bytes());
    for pack in packs {
        for file in pack.versioned() {
            hash.update(file.name.as_bytes());
            hash.update([0]);
            hash.update((file.text.len() as u64).to_be_bytes());
            hash.update(file.text.as_bytes());
        }
    }
    let digest = hex::encode(hash.finalize());
    format!("jr1-{}", &digest[..16])
}

/// The `rules_version` of every pack of this build, in the registry's order.
pub fn rules_version(packs: &[&dyn CountryPack]) -> String {
    let files: Vec<JobRuleFiles> = packs.iter().map(|pack| *pack.job_rule_files()).collect();
    rules_version_of(&files)
}

/// When a job of a pack must state a salary range (spec §6.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeRequired {
    /// Every job.
    Always,
    /// No job.
    Never,
    /// A job located in one of the rule's subdivisions, or a remote one when the rule says so.
    BySubdivision,
}

/// What a job's location tells the pay transparency rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PayFacts<'a> {
    pub remote: bool,
    pub subdivision: Option<&'a str>,
    pub has_range: bool,
}

/// A pack's pay transparency rule (spec §6.2). Its findings name rules of the pack's
/// `job_rules.tsv`, so `rules_version` covers them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PayTransparencyRule {
    pub range_required: RangeRequired,
    /// With [`RangeRequired::BySubdivision`]: the ISO 3166-2 codes whose law requires a range, in
    /// alphabetical order. Empty otherwise.
    pub subdivisions: &'static [&'static str],
    /// With [`RangeRequired::BySubdivision`]: whether a remote job needs a range wherever it is.
    pub remote_requires_range: bool,
    /// The rule of a job that needs a range and states none.
    pub range_required_rule: Option<&'static str>,
    /// The rule of a job that does not need a range and states none (a recommendation).
    pub range_recommended_rule: Option<&'static str>,
    /// With [`RangeRequired::BySubdivision`]: the rule of an onsite or hybrid job without a
    /// subdivision, whose requirement cannot be checked.
    pub subdivision_required_rule: Option<&'static str>,
}

impl PayTransparencyRule {
    /// A rule that never asks for anything.
    pub const NONE: Self = Self {
        range_required: RangeRequired::Never,
        subdivisions: &[],
        remote_requires_range: false,
        range_required_rule: None,
        range_recommended_rule: None,
        subdivision_required_rule: None,
    };

    /// The rules a job with `facts` breaks, in order: the location rule, then the pay rule.
    pub fn findings(&self, facts: PayFacts<'_>) -> Vec<&'static str> {
        let mut found = Vec::new();
        let required = match self.range_required {
            RangeRequired::Always => true,
            RangeRequired::Never => false,
            RangeRequired::BySubdivision => {
                if facts.remote {
                    self.remote_requires_range
                } else if let Some(code) = facts.subdivision {
                    self.subdivisions.binary_search(&code).is_ok()
                } else {
                    found.extend(self.subdivision_required_rule);
                    false
                }
            }
        };
        if !facts.has_range {
            found.extend(if required {
                self.range_required_rule
            } else {
                self.range_recommended_rule
            });
        }
        found
    }
}

/// Parses a pack's committed list of subdivisions with a pay transparency law: one line per
/// subdivision, its ISO 3166-2 code and the law, sorted by code. Panics on a malformed line, an
/// unsorted list, or a code that is not in `all` (the pack's subdivision list).
pub fn pay_transparency_subdivisions(file: RuleFile, all: &[&'static str]) -> Vec<&'static str> {
    let codes: Vec<&'static str> = data_lines(file)
        .map(|columns| {
            let [code, law] = columns[..] else {
                panic!("{}: malformed line {columns:?}", file.name);
            };
            assert!(!law.trim().is_empty(), "{}: {code} names no law", file.name);
            assert!(
                all.binary_search(&code).is_ok(),
                "{}: {code} is not a subdivision of the pack",
                file.name
            );
            code
        })
        .collect();
    assert!(
        codes.windows(2).all(|pair| pair[0] < pair[1]),
        "{}: not sorted, or a code is listed twice",
        file.name
    );
    codes
}

#[cfg(test)]
mod tests;

/// Known answers of stored or sent digests: a change of the hash libraries must not change them.
#[cfg(test)]
mod known_answers {
    use super::*;

    #[test]
    fn the_rules_version_is_fixed() {
        assert_eq!(rules_version_with(1, &[]), "jr1-b40711a88c703975");
    }
}
