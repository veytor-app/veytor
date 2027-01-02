//! The legal guardrail (job requisitions spec §6.3, §7.3; ADR 0005 §4): a pure, deterministic
//! check of a job's content against the anti-discrimination phrase rules of its Country Pack and
//! language, and against the pack's pay transparency rule. It never calls an LLM and never reads
//! the database.
//!
//! The rules come from the packs ([`CountryPackRegistry`]); nothing country-specific lives here
//! (REL-06). The phrases of the `generic` pack are the baseline every job is checked against;
//! the job's own pack adds its phrases and its pay transparency rule.
//!
//! A rule's scope says which fields it checks (ADR 0005 §6): a rule of scope `all` checks every
//! checked text, and a knockout rule checks only each knockout question's `question`, where it
//! finds a question about a protected characteristic. A knockout question's
//! `disqualifying_answer` is never read (spec decision P9): both answers sort candidates by what
//! the question asks.
//!
//! A finding's excerpt is the job's own text, which is staff free text: [`Finding`]'s `Debug`
//! output leaves it out (spec §4).

pub mod matcher;

use std::fmt;

use super::{JobContent, JobLanguage, WorkplaceType};
use crate::country_packs::job_rules::{PayFacts, PayTransparencyRule};
use crate::country_packs::{
    CountryCode, CountryPack, CountryPackRegistry, FieldKind, JobRule, PackJobRules, RuleCategory,
    Severity,
};

/// The guardrail.
pub struct JobGuardrail;

/// The result of a check (spec §6.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComplianceReport {
    /// The rule set the check ran with, such as `jr1-0123456789abcdef`.
    pub rules_version: String,
    /// In field order (title, description, each criterion's name and description, each knockout
    /// question, the city, then the location and pay findings), then by `start`, then by rule
    /// ID.
    pub findings: Vec<Finding>,
    /// Whether any finding is `block`.
    pub blocking: bool,
}

/// The place of a phrase finding in its field.
#[derive(Clone, PartialEq, Eq)]
pub struct TextMatch {
    /// UTF-16 code unit offsets into the field: on character boundaries of the original text.
    pub start: usize,
    pub end: usize,
    /// The matched text: the field's characters between `start` and `end`.
    pub excerpt: String,
}

/// One rule a job breaks.
#[derive(Clone, PartialEq, Eq)]
pub struct Finding {
    pub rule_id: &'static str,
    pub severity: Severity,
    pub category: RuleCategory,
    pub legal_reference: &'static str,
    /// The JSON pointer of the field, such as `/requirements_json/criteria/2/name`.
    pub pointer: String,
    /// Where the phrase is; `None` for a pay or location finding.
    pub text: Option<TextMatch>,
}

impl Finding {
    /// The stable code of the finding: `compliance.<rule_id>`.
    pub fn code(&self) -> String {
        format!("compliance.{}", self.rule_id)
    }
}

impl fmt::Debug for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The excerpt is staff free text: only the offsets appear.
        f.debug_struct("Finding")
            .field("rule_id", &self.rule_id)
            .field("severity", &self.severity)
            .field("pointer", &self.pointer)
            .field("span", &self.text.as_ref().map(|t| (t.start, t.end)))
            .finish_non_exhaustive()
    }
}

/// The pointer of a pay finding: the salary's lower bound, as a request names it.
pub const PAY_POINTER: &str = "/salary_min_cents";
/// The pointer of a location finding: the subdivision, as a request names it.
pub const LOCATION_POINTER: &str = "/location_subdivision_code";

/// The rules a check applies: the phrase rule sets in order (the baseline first), and the pay
/// transparency rule.
pub struct RuleSets<'a> {
    pub phrases: Vec<&'a PackJobRules>,
    pub pay: PayTransparencyRule,
    pub rules_version: &'a str,
}

impl JobGuardrail {
    /// Checks `content` with the rules of this build: the baseline, the pack of the job's
    /// country, and that pack's pay transparency rule.
    pub fn check(content: &JobContent) -> ComplianceReport {
        let country = content.location.country;
        let pack = CountryPackRegistry::for_country(country);
        Self::check_with(
            content,
            &RuleSets {
                phrases: phrase_sets(pack),
                pay: pack.pay_transparency(country),
                rules_version: CountryPackRegistry::rules_version(),
            },
        )
    }

    /// Checks free texts that are not a job's content, with the phrase rules of the job's
    /// `language` and `country`: the baseline and the country's pack, as [`Self::check`] runs
    /// them on a field of the same `kind`. Pay and location rules do not apply. Findings are in
    /// the order of `fields`, each field's by `start`, then rule ID.
    ///
    /// The screening questions use it (async screening spec §7.4): each question, criterion, and
    /// follow-up is checked as a [`FieldKind::KnockoutQuestion`], so it meets the rules of scope
    /// `all` and the knockout rules.
    pub fn check_fields(
        fields: &[CheckedField<'_>],
        language: JobLanguage,
        country: CountryCode,
    ) -> Vec<Finding> {
        let pack = CountryPackRegistry::for_country(country);
        let phrases = phrase_sets(pack);
        fields
            .iter()
            .flat_map(|field| phrase_findings(field, language, &phrases))
            .collect()
    }

    /// Checks one free text that is not part of a job, such as a search query (talent search
    /// spec C8; assessments spec §5.1.2): the phrase rules of the baseline and of `country`'s
    /// pack whose scope applies to `kind`, in `language`. Never the pay or location rules.
    ///
    /// Findings are sorted by `start`, then rule ID, with `start` and `end` in `text`. Their
    /// pointer is empty: the caller knows where the text came from and sets it.
    pub fn check_text(
        text: &str,
        country: CountryCode,
        kind: FieldKind,
        language: JobLanguage,
    ) -> Vec<Finding> {
        let pack = CountryPackRegistry::for_country(country);
        let field = CheckedField::new(String::new(), text, kind);
        let sets = phrase_sets(pack);
        #[cfg(feature = "test-support")]
        if let Ok(findings) = ADDITIONAL_TEXT_RULES.try_with(|rules| {
            let mut sets = sets.clone();
            sets.push(rules);
            phrase_findings(&field, language, &sets)
        }) {
            return findings;
        }
        phrase_findings(&field, language, &sets)
    }

    /// Checks `content` with `rules`.
    ///
    /// Findings are in document order: the fields of [`checked_fields`] in its order (title,
    /// description, criteria and questions by index, city), each field's findings by `start`, then rule ID, and the
    /// pay and location findings last. ADR 0005 §4 sorts by field pointer instead; a pointer sort
    /// would put criterion 10 before criterion 2.
    pub fn check_with(content: &JobContent, rules: &RuleSets<'_>) -> ComplianceReport {
        let mut findings = Vec::new();
        for field in checked_fields(content) {
            findings.extend(phrase_findings(&field, content.language, &rules.phrases));
        }
        let facts = PayFacts {
            remote: content.workplace_type == WorkplaceType::Remote,
            subdivision: content.location.subdivision.as_deref(),
            has_range: content.salary.is_some(),
        };
        for rule_id in rules.pay.findings(facts) {
            let rule = find_rule(&rules.phrases, rule_id);
            // Every pay rule ID is in its pack's `job_rules.tsv` (a unit test checks it).
            debug_assert!(rule.is_some(), "pay rule {rule_id} is in no job_rules.tsv");
            let Some(rule) = rule else {
                continue;
            };
            let category = rule.category;
            findings.push(finding(
                rule,
                if category == RuleCategory::Location {
                    LOCATION_POINTER.to_owned()
                } else {
                    PAY_POINTER.to_owned()
                },
                None,
            ));
        }
        let blocking = findings.iter().any(|f| f.severity == Severity::Block);
        ComplianceReport {
            rules_version: rules.rules_version.to_owned(),
            findings,
            blocking,
        }
    }
}

#[cfg(feature = "test-support")]
tokio::task_local! {
    static ADDITIONAL_TEXT_RULES: PackJobRules;
}

/// Simulate a rule update for one test task without changing the global registry.
#[cfg(feature = "test-support")]
pub async fn with_additional_text_rules<T>(
    rules: PackJobRules,
    operation: impl Future<Output = T>,
) -> T {
    ADDITIONAL_TEXT_RULES.scope(rules, operation).await
}

/// The phrase rule sets of a check in `pack`'s countries: the baseline, then the pack's own
/// rules, unless the pack is the baseline itself.
fn phrase_sets(pack: &dyn CountryPack) -> Vec<&PackJobRules> {
    let baseline = CountryPackRegistry::baseline_job_rules();
    let mut sets = vec![baseline];
    if pack.job_rules().pack != baseline.pack {
        sets.push(pack.job_rules());
    }
    sets
}

fn find_rule(sets: &[&PackJobRules], id: &str) -> Option<JobRule> {
    sets.iter().find_map(|set| set.rule(id)).copied()
}

fn finding(rule: JobRule, pointer: String, text: Option<TextMatch>) -> Finding {
    Finding {
        rule_id: rule.id,
        severity: rule.severity,
        category: rule.category,
        legal_reference: rule.legal_reference,
        pointer,
        text,
    }
}

/// One text the guardrail checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedField<'a> {
    /// The field's JSON pointer, such as `/knockout_questions/0/question`.
    pub pointer: String,
    pub text: &'a str,
    /// Which rules run on it: knockout rules only on a knockout question.
    pub kind: FieldKind,
}

impl<'a> CheckedField<'a> {
    fn new(pointer: String, text: &'a str, kind: FieldKind) -> Self {
        Self {
            pointer,
            text,
            kind,
        }
    }
}

/// Every free text a candidate or the public sees (spec §6.3), with its JSON pointer and kind,
/// in field order: the title, the description, each criterion's name and description, each
/// knockout question, and the city and the department when they are set. A knockout question's `disqualifying_answer`
/// is not among them (spec decision P9).
pub fn checked_fields(content: &JobContent) -> Vec<CheckedField<'_>> {
    let text = |pointer: &str, value| CheckedField::new(pointer.to_owned(), value, FieldKind::Text);
    let mut fields = vec![
        text("/title", content.title.as_str()),
        text("/description", content.description.as_str()),
    ];
    for (index, criterion) in content.requirements.criteria.iter().enumerate() {
        fields.push(text(
            &format!("/requirements_json/criteria/{index}/name"),
            &criterion.name,
        ));
        fields.push(text(
            &format!("/requirements_json/criteria/{index}/description"),
            &criterion.description,
        ));
    }
    for (index, question) in content.knockout_questions.iter().enumerate() {
        fields.push(CheckedField::new(
            format!("/knockout_questions/{index}/question"),
            &question.question,
            FieldKind::KnockoutQuestion,
        ));
    }
    if let Some(city) = &content.location.city {
        fields.push(text("/location_city", city));
    }
    if let Some(department) = &content.department {
        fields.push(text("/department", department));
    }
    fields
}

/// The phrase findings of one field, sorted by `start`, then rule ID. Only the rules whose scope
/// applies to the field's kind run on it (ADR 0005 §6). Overlapping matches of
/// different rules are all kept. Of overlapping matches of one rule, only the first (then the
/// longest) is kept, also when they start at different words: one rule reports one stretch of
/// text once, which is wider than ADR 0005 §4's "the same rule at the same place".
fn phrase_findings(
    field: &CheckedField<'_>,
    language: JobLanguage,
    sets: &[&PackJobRules],
) -> Vec<Finding> {
    let (pointer, text) = (field.pointer.as_str(), field.text);
    // (rule, where in `text`)
    let mut matches: Vec<(JobRule, std::ops::Range<usize>, TextMatch)> = Vec::new();
    for words in matcher::readings(text) {
        for (at, word) in words.iter().enumerate() {
            for set in sets {
                for phrase in set.phrases_starting_with(language, &word.text) {
                    if let Some(rule) = find_rule(sets, phrase.rule_id)
                        && rule.scope.applies_to(field.kind)
                        && matcher::matches_at(&phrase.tokens, &words, at)
                    {
                        // `{end}` matches no word, so it is not part of the matched run.
                        let last = &words[at + matcher::word_token_count(&phrase.tokens) - 1];
                        let bytes = word.start_byte..last.end_byte;
                        let place = TextMatch {
                            start: word.start_utf16,
                            end: last.end_utf16,
                            excerpt: text[bytes.clone()].to_owned(),
                        };
                        matches.push((rule, bytes, place));
                    }
                }
            }
        }
    }
    matches.sort_by(|a, b| {
        (a.0.id, a.1.start, std::cmp::Reverse(a.1.end)).cmp(&(
            b.0.id,
            b.1.start,
            std::cmp::Reverse(b.1.end),
        ))
    });
    matches.dedup_by(|next, kept| next.0.id == kept.0.id && next.1.start < kept.1.end);
    let mut findings: Vec<Finding> = matches
        .into_iter()
        .map(|(rule, _, place)| finding(rule, pointer.to_owned(), Some(place)))
        .collect();
    findings.sort_by(|a, b| {
        let start = |f: &Finding| f.text.as_ref().map_or(0, |t| t.start);
        (start(a), a.rule_id).cmp(&(start(b), b.rule_id))
    });
    findings
}

#[cfg(test)]
mod tests;
