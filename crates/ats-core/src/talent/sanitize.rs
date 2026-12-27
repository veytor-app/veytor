//! The sanitized profile (talent pool search spec §6.2, revision 2; ADR 0012 section 1): the only
//! place that turns a parse into what is indexed and embedded. Its inputs are the parse, never a
//! column of `candidates`.

use std::collections::HashSet;
use std::ops::Range;

use crate::candidates::identity::{normalize_email, normalize_linkedin_url};
use crate::resumes::ParsedProfile;
use crate::resumes::profile::{Month, last_used};

use super::protected::without_protected_terms;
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
        let ranges = merged(contacts(field).into_iter().map(|c| c.range).collect());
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

    // The search document leaves out the words a query leaves out, so that no word of another
    // meaning that stems like one of them finds it (spec §6.2). The skill keys and the embedded
    // text keep them.
    let ranked = |fields: &[String]| {
        fields
            .iter()
            .map(|field| without_protected_terms(field))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let employers: Vec<String> = employers.iter().map(|employer| clean(employer)).collect();
    let mut source_text = without_protected_terms(&clean(&source));
    if let Some((cut, _)) = source_text.char_indices().nth(SOURCE_TEXT_INDEX_CHARS) {
        source_text.truncate(cut);
    }
    ProfileInputs {
        skill_keys: profile_skill_keys(names.iter().map(String::as_str)),
        skills: ranked(&names),
        titles: ranked(&titles),
        employers: ranked(&employers),
        source_text,
        embedded: embedded.join("\n"),
    }
}

/// An email address or a LinkedIn profile URL written in a text, and the parts of it that must
/// not be indexed on their own.
pub(super) struct Contact {
    pub(super) range: Range<usize>,
    fragments: Vec<String>,
}

/// The contacts of a canonical text. Emails and LinkedIn URLs are found independently anywhere
/// in the text, so contacts glued to each other are all found, and their ranges may overlap.
/// Phones and tax IDs are number runs, which the sanitized profile removes whole.
fn contacts(text: &str) -> Vec<Contact> {
    let mut found = linkedin_urls(text);
    found.extend(emails(text));
    for contact in &mut found {
        contact.fragments.retain(|f| f.chars().count() >= 2);
    }
    found
}

/// The length of the longest start of `text` whose characters all satisfy `keep`.
fn leading_len(text: &str, keep: impl Fn(char) -> bool) -> usize {
    text.find(|c| !keep(c)).unwrap_or(text.len())
}

/// Where the longest end of `text` whose characters all satisfy `keep` begins.
fn trailing_start(text: &str, keep: impl Fn(char) -> bool) -> usize {
    text.char_indices()
        .rev()
        .take_while(|(_, c)| keep(*c))
        .last()
        .map_or(text.len(), |(at, _)| at)
}

/// A character a LinkedIn profile handle can hold, percent-encoded or not.
fn in_handle(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '-' | '_' | '%')
}

/// Where a URL ends, after its path or after its query or fragment.
#[derive(Default, Clone, Copy)]
struct UrlTail {
    /// The end of the path, query or fragment, with its trailing punctuation.
    end: usize,
    /// Where a URL that ends here stops, without its trailing punctuation.
    url_end: usize,
    /// The last `://` and the last control character a normalizer would see after a path.
    last_scheme: Option<usize>,
    last_control: Option<usize>,
}

/// The run of path characters that one or more hosts share, read once.
#[derive(Default)]
struct PathRun {
    end: usize,
    /// Where the URL's part before the query ends, without trailing slashes.
    head_end: usize,
    /// The first `in` segment at or after the last host that looked for one.
    in_segment: Option<Option<usize>>,
    /// The `in` segment whose handle is already among the fragments.
    handle_added: Option<usize>,
    /// Where the URL of every host in this run ends.
    tail: UrlTail,
}

/// Where the first `in` segment of `path` begins.
fn in_segment(path: &str) -> Option<usize> {
    let mut at = 0;
    for segment in path.split('/') {
        if segment.eq_ignore_ascii_case("in") {
            return Some(at);
        }
        at += segment.len() + 1;
    }
    None
}

/// Many hosts can share one path and one query, so each end is found once and the work stays
/// linear in the length of the text.
pub(super) fn linkedin_urls(text: &str) -> Vec<Contact> {
    const HOST: &str = "linkedin.com/";
    let lower = text.to_ascii_lowercase();
    let mut found = Vec::new();
    let mut path = PathRun::default();
    // The last query or fragment read, which the path runs inside it share.
    let mut query = UrlTail::default();
    for (at, _) in lower.match_indices(HOST) {
        // The host's own start: subdomains and a scheme, but not a label glued before.
        let mut from = trailing_start(&text[..at], |c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '-')
        });
        if let Some(scheme) = text[..from].strip_suffix("://") {
            from = trailing_start(scheme, |c| c.is_ascii_alphabetic());
        }
        let path_from = at + HOST.len();
        if path_from > path.end {
            let path_end = path_from
                + leading_len(&text[path_from..], |c| {
                    in_handle(c) || matches!(c, '/' | '.')
                });
            let read = |end: usize| {
                let url_end = text[..end]
                    .trim_end_matches(|c: char| !c.is_alphanumeric() && c != '/')
                    .len();
                let rest = &text[path_end..url_end.max(path_end)];
                UrlTail {
                    end,
                    url_end,
                    last_scheme: rest.rfind("://").map(|i| path_end + i),
                    last_control: rest.rfind(char::is_control).map(|i| path_end + i),
                }
            };
            let tail = if !text[path_end..].starts_with(['?', '#']) {
                read(path_end)
            } else {
                if path_end >= query.end {
                    let end = path_end
                        + leading_len(&text[path_end..], |c| {
                            !c.is_whitespace() && !",;|<>()\"'".contains(c)
                        });
                    query = read(end);
                }
                query
            };
            path = PathRun {
                end: path_end,
                head_end: text[..tail.url_end.min(path_end)]
                    .trim_end_matches('/')
                    .len(),
                tail,
                ..PathRun::default()
            };
        }

        // The handle as written: the segment after the first `in` segment.
        let section = match path.in_segment {
            Some(section) if section.is_none_or(|section| section >= path_from) => section,
            _ => {
                let section = in_segment(&text[path_from..path.end]).map(|i| path_from + i);
                path.in_segment = Some(section);
                section
            }
        };
        let handle = section
            .and_then(|section| text.get(section + "in/".len()..path.end))
            .filter(|rest| rest.starts_with(in_handle));

        // The normalizer reads only what is before the query, and a profile path has at most
        // three segments, so a long path or query is never copied for each of its hosts.
        let head = &text[from..path.head_end.max(from)];
        let has_scheme = text[from..at].contains("://");
        let after = |last: Option<usize>| last.is_some_and(|last| last >= path.end);
        let canonical = if after(path.tail.last_control)
            || (!has_scheme && after(path.tail.last_scheme))
            || text[path_from..path.head_end.max(path_from)]
                .split('/')
                .nth(3)
                .is_some()
        {
            None
        } else if has_scheme {
            normalize_linkedin_url(head).ok()
        } else {
            normalize_linkedin_url(&format!("https://{head}")).ok()
        };
        // A profile URL goes with its handle even when it does not normalize.
        if handle.is_none() && canonical.is_none() {
            continue;
        }
        // A handle that several hosts share is one fragment.
        let written = handle
            .filter(|_| path.handle_added != section)
            .map(|rest| &rest[..leading_len(rest, in_handle)]);
        if written.is_some() {
            path.handle_added = section;
        }
        // The slug as written too, which a percent-encoded URL spells differently.
        let slug = canonical.as_deref().and_then(|url| url.rsplit('/').next());
        found.push(Contact {
            range: from..path.tail.url_end,
            fragments: slug.into_iter().chain(written).map(fold).collect(),
        });
    }
    found
}

pub(super) fn emails(text: &str) -> Vec<Contact> {
    let mut found = Vec::new();
    for (at, _) in text.match_indices('@') {
        let from = trailing_start(&text[..at], |c| c.is_alphanumeric() || "._%+-".contains(c));
        let end = at
            + 1
            + leading_len(&text[at + 1..], |c| {
                c.is_alphanumeric() || matches!(c, '.' | '-')
            });
        let part = &text[from..end];
        let address = part.trim_matches(|c: char| !c.is_alphanumeric());
        if normalize_email(address).is_some()
            && let Some((local, _)) = address.split_once('@')
        {
            let start = from + part.find(address).unwrap_or_default();
            let base = local.split('+').next().unwrap_or_default();
            found.push(Contact {
                range: start..start + address.len(),
                fragments: [local, base].into_iter().map(fold).collect(),
            });
        }
    }
    found
}

/// The ranges in order, with those that overlap joined.
fn merged(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.sort_by_key(|range| range.start);
    let mut out: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges {
        match out.last_mut() {
            Some(last) if range.start < last.end => last.end = last.end.max(range.end),
            _ => out.push(range),
        }
    }
    out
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
    use proptest::prelude::*;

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
    fn contacts_glued_to_each_other_all_go() {
        const EMAIL: &str = "jane@example.test";
        const URL: &str = "linkedin.com/in/janeq";
        let mut texts = vec![
            format!("{URL}/details/experience"),
            format!("https://www.{URL}/details/experience?x=1"),
            "linkedin.com/in/janeq.sample!x".to_owned(),
            format!("{EMAIL}{URL}"),
        ];
        for glue in ["|", ",", ";", "/"] {
            texts.push(format!("{EMAIL}{glue}{URL}"));
            texts.push(format!("{URL}{glue}{EMAIL}"));
        }
        for contact in texts {
            let text = format!("Rust {contact} engineer");
            for inputs in [
                profile(&parse("Java", "Lead", "Acme"), &text, received()),
                profile(&parse(&text, "Lead", "Acme"), "", received()),
            ] {
                let out = all(&inputs).to_lowercase();
                for part in ["jane", "linkedin", "example"] {
                    assert!(!out.contains(part), "{part} of {contact} in {out:?}");
                }
            }
        }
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

    /// [`linkedin_urls`] as it was before it shared path and query ends between hosts: the
    /// reference for what must be found.
    fn linkedin_urls_rescanning(text: &str) -> Vec<Contact> {
        const HOST: &str = "linkedin.com/";
        let lower = text.to_ascii_lowercase();
        let mut found = Vec::new();
        for (at, _) in lower.match_indices(HOST) {
            let mut from = trailing_start(&text[..at], |c| {
                c.is_ascii_alphanumeric() || matches!(c, '.' | '-')
            });
            if let Some(scheme) = text[..from].strip_suffix("://") {
                from = trailing_start(scheme, |c| c.is_ascii_alphabetic());
            }
            let path_from = at + HOST.len();
            let mut end = path_from
                + leading_len(&text[path_from..], |c| {
                    in_handle(c) || matches!(c, '/' | '.')
                });
            if text[end..].starts_with(['?', '#']) {
                end += leading_len(&text[end..], |c| {
                    !c.is_whitespace() && !",;|<>()\"'".contains(c)
                });
            }
            let url = text[from..end].trim_end_matches(|c: char| !c.is_alphanumeric() && c != '/');
            let written = text[path_from..end]
                .split(['?', '#'])
                .next()
                .unwrap_or_default()
                .split('/')
                .skip_while(|segment| !segment.eq_ignore_ascii_case("in"))
                .nth(1)
                .map(|segment| &segment[..leading_len(segment, in_handle)])
                .filter(|handle| !handle.is_empty());
            let with_scheme = if url.contains("://") {
                url.to_owned()
            } else {
                format!("https://{url}")
            };
            let canonical = normalize_linkedin_url(&with_scheme).ok();
            if written.is_none() && canonical.is_none() {
                continue;
            }
            let slug = canonical.as_deref().and_then(|url| url.rsplit('/').next());
            found.push(Contact {
                range: from..from + url.len(),
                fragments: slug.into_iter().chain(written).map(fold).collect(),
            });
        }
        found
    }

    /// What a text loses to its LinkedIn URLs: every range, and the set of fragments.
    fn removed(found: Vec<Contact>) -> (Vec<Range<usize>>, HashSet<String>) {
        let ranges = found.iter().map(|c| c.range.clone()).collect();
        let fragments = found.into_iter().flat_map(|c| c.fragments).collect();
        (ranges, fragments)
    }

    const PIECES: [&str; 40] = [
        "linkedin.com/",
        "linkedin.com/",
        "linkedin.com/in/",
        "LinkedIn.com/",
        "www.",
        "br.",
        "x",
        "https://",
        "http://",
        "://",
        "in/",
        "IN",
        "/",
        "//",
        "janeq",
        "ab",
        "pt-br",
        ".",
        "-",
        "_",
        "%C3%A3",
        "%",
        "é",
        "e\u{301}",
        "?",
        "#",
        "&",
        "=",
        ":",
        "@",
        "jane@example.test",
        " ",
        "\n",
        "|",
        ",",
        "!",
        "\"",
        "(",
        "\u{1}",
        "\u{85}",
    ];

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(4096))]

        #[test]
        fn the_linear_scan_removes_what_the_rescanning_one_did(
            pieces in proptest::collection::vec(proptest::sample::select(&PIECES[..]), 0..24),
        ) {
            let text = pieces.concat();
            prop_assert_eq!(
                removed(linkedin_urls(&text)),
                removed(linkedin_urls_rescanning(&text)),
                "{:?}", text
            );
        }
    }

    #[test]
    fn hosts_that_share_a_path_or_a_query_are_scanned_once() {
        for (start, repeated) in [
            ("", "linkedin.com/in/x/"),
            ("", "linkedin.com/x/"),
            ("linkedin.com/in/x?", "linkedin.com/in/x?"),
            // One query, in which a path with no query of its own sits between two with one.
            ("linkedin.com/in/x?", "linkedin.com/&linkedin.com/?"),
        ] {
            let text = format!("{start}{}", repeated.repeat(200_000 / repeated.len()));
            let began = std::time::Instant::now();
            linkedin_urls(&text);
            let took = began.elapsed();
            assert!(took.as_secs() < 10, "{repeated}: {took:?}");
        }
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
    fn the_search_document_leaves_out_words_for_sex_or_age_and_nothing_else_does() {
        let inputs = profile(
            &parse("Male grooming", "Female Nurse", "Young Minds"),
            "A man who worked in women's health in Le Mans",
            received(),
        );

        assert_eq!(inputs.skills, "grooming");
        assert_eq!(inputs.titles, "Nurse");
        assert_eq!(inputs.employers, "Minds");
        assert_eq!(
            inputs.source_text,
            "A   who worked in women's health in Le Mans"
        );
        assert_eq!(
            inputs.embedded,
            "Female Nurse (2019-03 – present)\nMale grooming\nEnglish"
        );
        assert_eq!(inputs.skill_keys, ["grooming", "male", "male grooming"]);
    }

    #[test]
    fn a_long_resume_is_cut_after_the_words_for_sex_or_age_are_left_out() {
        let text = format!("{}{}", "male ".repeat(100), "é".repeat(100_050));

        let inputs = profile(&parse("a", "b", "c"), &text, received());

        assert_eq!(inputs.source_text, "é".repeat(SOURCE_TEXT_INDEX_CHARS));
    }

    #[test]
    fn a_long_resume_is_cut_after_it_is_cleaned() {
        let inputs = profile(&parse("a", "b", "c"), &"é".repeat(100_050), received());
        assert_eq!(inputs.source_text.chars().count(), SOURCE_TEXT_INDEX_CHARS);
    }
}
