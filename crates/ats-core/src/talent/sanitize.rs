//! The sanitized profile (talent pool search spec §6.2, revision 2; ADR 0012 section 1): the only
//! place that turns a parse into what is indexed and embedded. Its inputs are the parse, never a
//! column of `candidates`.

use std::collections::HashSet;
use std::ops::Range;

use crate::candidates::identity::{normalize_email, normalize_linkedin_url};
use crate::resumes::ParsedProfile;
use crate::resumes::profile::{Month, last_used};

use super::skills::profile_skill_keys;
use super::text::{canonical_text, without, without_numbers};

/// The part of a resume's text the search document reads.
pub const SOURCE_TEXT_INDEX_CHARS: usize = 100_000;

/// What the search document, the skill keys and the embedding are built from. Candidate PII, so
/// there is no `Debug`.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ProfileInputs {
    pub skills: String,
    pub titles: String,
    pub employers: String,
    pub source_text: String,
    pub skill_keys: Vec<String>,
    /// The text to embed. It holds no name, contact, employer or school (ATS-006 P3).
    pub embedded: String,
}

/// The sanitized profile of a parse. `received` is the month the document was received.
pub fn profile(parse: &ParsedProfile, source_text: &str, received: Month) -> ProfileInputs {
    let source = canonical_text(source_text);
    let titles: Vec<String> = parse
        .positions
        .iter()
        .map(|p| canonical_text(&p.title))
        .collect();
    let employers: Vec<String> = parse
        .positions
        .iter()
        .filter_map(|p| p.employer.as_deref())
        .map(canonical_text)
        .collect();
    let names: Vec<String> = parse
        .skills
        .iter()
        .map(|s| canonical_text(&s.name))
        .collect();
    let languages: Vec<String> = parse
        .languages
        .iter()
        .map(|l| canonical_text(&l.language))
        .collect();

    let fields = titles
        .iter()
        .chain(&employers)
        .chain(&names)
        .chain(&languages)
        .chain([&source]);
    let fragments: HashSet<String> = fields
        .flat_map(|field| contacts(field).into_iter().flat_map(|c| c.fragments))
        .collect();
    let clean = |field: &str| {
        let ranges: Vec<_> = contacts(field).into_iter().map(|c| c.range).collect();
        without_numbers(&without_fragments(&without(field, &ranges), &fragments))
            .trim()
            .to_owned()
    };

    let names: Vec<String> = names.iter().map(|name| clean(name)).collect();
    let titles: Vec<String> = titles.iter().map(|title| clean(title)).collect();
    let mut embedded = Vec::new();
    for (position, title) in parse.positions.iter().zip(&titles) {
        // The dates come from the date fields, never from text.
        let (Some(start), end) = (
            Month::parse(&position.start),
            position.end.as_deref().and_then(Month::parse),
        ) else {
            continue;
        };
        let end = end.map_or_else(|| "present".to_owned(), |end| end.to_string());
        if !title.is_empty() {
            embedded.push(format!("{title} ({start} – {end})"));
        }
    }
    for (skill, name) in parse.skills.iter().zip(&names) {
        if name.is_empty() {
            continue;
        }
        embedded.push(match last_used(skill, received) {
            Some(month) => format!("{name} (last used {month})"),
            None => name.clone(),
        });
    }
    embedded.extend(
        languages
            .iter()
            .map(|language| clean(language))
            .filter(|language| !language.is_empty()),
    );

    let mut source_text = clean(&source);
    if let Some((cut, _)) = source_text.char_indices().nth(SOURCE_TEXT_INDEX_CHARS) {
        source_text.truncate(cut);
    }
    ProfileInputs {
        skill_keys: profile_skill_keys(names.iter().map(String::as_str)),
        skills: names.join("\n"),
        titles: titles.join("\n"),
        employers: employers
            .iter()
            .map(|employer| clean(employer))
            .collect::<Vec<_>>()
            .join("\n"),
        source_text,
        embedded: embedded.join("\n"),
    }
}

/// An email address or a LinkedIn profile URL written in a text, and the parts of it that must
/// not be indexed on their own.
struct Contact {
    range: Range<usize>,
    fragments: Vec<String>,
}

/// The contacts of a canonical text, in order. Phones and tax IDs are number runs, which the
/// sanitized profile removes whole.
fn contacts(text: &str) -> Vec<Contact> {
    let mut found = Vec::new();
    for (start, word) in words(text) {
        let lower = word.to_ascii_lowercase();
        if let Some(at) = lower.find("linkedin.com/") {
            // The host's own start: a scheme and subdomains, but not a label glued before.
            let from = lower[..at]
                .rfind(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '/' | ':')))
                .map_or(0, |i| {
                    i + lower[i..].chars().next().map_or(1, char::len_utf8)
                });
            let url = word[from..].trim_end_matches(|c: char| !c.is_alphanumeric() && c != '/');
            let with_scheme = if url.contains("://") {
                url.to_owned()
            } else {
                format!("https://{url}")
            };
            if let Ok(canonical) = normalize_linkedin_url(&with_scheme) {
                let slug = canonical.rsplit('/').next().unwrap_or_default().to_owned();
                // The slug as written too, which a percent-encoded URL spells differently.
                let written = url
                    .split(['?', '#'])
                    .next()
                    .unwrap_or_default()
                    .split('/')
                    .skip_while(|segment| !segment.eq_ignore_ascii_case("in"))
                    .nth(1)
                    .unwrap_or_default();
                found.push(Contact {
                    range: start + from..start + from + url.len(),
                    fragments: [slug.as_str(), written].into_iter().map(fold).collect(),
                });
            }
        } else if word.contains('@') {
            let email = |c: char| c.is_alphanumeric() || "@._%+-".contains(c);
            let mut from = 0;
            for part in word.split_inclusive(|c| !email(c)) {
                let address = part.trim_matches(|c: char| !c.is_alphanumeric());
                if normalize_email(address).is_some()
                    && let Some((local, _)) = address.split_once('@')
                {
                    let offset = from + part.find(address).unwrap_or_default();
                    let base = local.split('+').next().unwrap_or_default();
                    found.push(Contact {
                        range: start + offset..start + offset + address.len(),
                        fragments: [local, base].into_iter().map(fold).collect(),
                    });
                }
                from += part.len();
            }
        }
    }
    for contact in &mut found {
        contact.fragments.retain(|f| f.chars().count() >= 2);
    }
    found
}

/// The whitespace-separated words of `text` with their byte offsets.
fn words(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.split_whitespace()
        .map(|word| (word.as_ptr() as usize - text.as_ptr() as usize, word))
}

/// A contact fragment as it is compared: case-folded, with its separators ignored.
fn fold(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '.' | '_' | '-' | '+'))
        .flat_map(char::to_lowercase)
        .collect()
}

/// `text` without every whole run of letters, digits and separators that is a fragment.
fn without_fragments(text: &str, fragments: &HashSet<String>) -> String {
    let in_run = |c: char| c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '+' | '%');
    let mut ranges = Vec::new();
    let mut from = 0;
    for part in text.split_inclusive(|c| !in_run(c)) {
        let run = part.trim_end_matches(|c| !in_run(c));
        if fragments.contains(&fold(run)) {
            ranges.push(from..from + run.len());
        }
        from += part.len();
    }
    without(text, &ranges)
}

#[cfg(test)]
mod tests {
    use crate::resumes::{ProfileLanguage, ProfilePosition, ProfileSkill};

    use super::*;

    const KEYS: [&str; 6] = [
        "529.982.247-25",
        "52998224725",
        "jane.q.candidate@example.test",
        "https://www.linkedin.com/in/janeq-sample",
        "+55 11 98765-4321",
        "4321",
    ];

    fn parse(skill: &str, title: &str, employer: &str) -> ParsedProfile {
        ParsedProfile {
            version: 1,
            location: Default::default(),
            positions: vec![ProfilePosition {
                title: title.to_owned(),
                employer: Some(employer.to_owned()),
                start: "2019-03".to_owned(),
                end: None,
            }],
            skills: vec![ProfileSkill {
                name: skill.to_owned(),
                windows: Vec::new(),
            }],
            languages: vec![ProfileLanguage {
                language: "English".to_owned(),
                level: None,
            }],
        }
    }

    fn all(inputs: &ProfileInputs) -> String {
        [
            &inputs.skills,
            &inputs.titles,
            &inputs.employers,
            &inputs.source_text,
            &inputs.embedded,
            &inputs.skill_keys.join("\n"),
        ]
        .map(String::as_str)
        .join("\n")
    }

    fn received() -> Month {
        Month::parse("2026-01").expect("a month")
    }

    #[test]
    fn no_key_of_the_resume_reaches_any_output() {
        for key in KEYS {
            // Also with invisible characters and fullwidth digits inside.
            let hidden = key
                .replacen('2', "\u{200B}２", 1)
                .replacen('a', "a\u{AD}", 1);
            for key in [key.to_owned(), hidden] {
                let text = format!("Rust {key} engineer");
                let inputs = profile(&parse(&text, &text, &text), &text, received());
                let out = all(&inputs);
                for part in ["529", "98765", "4321", "jane", "linkedin", "example"] {
                    assert!(!out.to_lowercase().contains(part), "{part} in {out:?}");
                }
                assert!(inputs.source_text.starts_with("Rust"), "{out}");
                assert!(inputs.source_text.ends_with("engineer"), "{out}");
            }
        }
    }

    #[test]
    fn a_contact_fragment_goes_and_a_longer_word_stays() {
        let source = "jane.q.candidate@example.test linkedin.com/in/janeq-sample";
        for (skill, title) in [
            ("jane.q.candidate", "janeq-sample"),
            ("Jane_Q_Candidate", "Lead (JaneQ.Sample)"),
        ] {
            let inputs = profile(&parse(skill, title, "Acme"), source, received());
            let out = all(&inputs).to_lowercase();
            assert!(!out.contains("jane"), "{out}");
        }
        let inputs = profile(
            &parse("janeqcandidates", "Sample", "Acme"),
            source,
            received(),
        );
        assert_eq!(inputs.skills, "janeqcandidates");
        assert_eq!(inputs.titles, "Sample");
    }

    #[test]
    fn a_percent_encoded_handle_goes_in_both_spellings() {
        let inputs = profile(
            &parse("joão-silva", "jo%C3%A3o-silva", "Acme"),
            "www.linkedin.com/in/jo%C3%A3o-silva/",
            received(),
        );
        assert!(!all(&inputs).contains("silva"));
    }

    #[test]
    fn numbers_go_and_position_dates_stay() {
        let inputs = profile(
            &parse("Java 17", "Engineer 2021", "Level 3 Labs"),
            "Since 2019, version 4.12, 7 teams",
            received(),
        );
        assert_eq!(inputs.skills, "Java");
        assert_eq!(inputs.titles, "Engineer");
        assert_eq!(inputs.employers, "Level 3 Labs");
        assert_eq!(inputs.source_text, "Since  , version  , 7 teams");
        assert_eq!(
            inputs.embedded,
            "Engineer (2019-03 – present)\nJava\nEnglish"
        );
        assert_eq!(inputs.skill_keys, ["java"]);
    }

    #[test]
    fn a_long_resume_is_cut_after_it_is_cleaned() {
        let inputs = profile(&parse("a", "b", "c"), &"é".repeat(100_050), received());
        assert_eq!(inputs.source_text.chars().count(), SOURCE_TEXT_INDEX_CHARS);
    }
}
