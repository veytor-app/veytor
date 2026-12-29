//! The only code that turns text into skill keys (talent pool search spec §6.4; ADR 0012
//! section 9).

use std::collections::BTreeSet;

use crate::resumes::profile::normalize_name;

use super::text::{canonical_text, without_numbers};

/// The most tokens one key joins.
const MAX_KEY_TOKENS: usize = 4;
/// The most keys one profile holds.
pub const MAX_PROFILE_SKILL_KEYS: usize = 4_000;

fn tokens(text: &str) -> Vec<String> {
    normalize_name(&without_numbers(&canonical_text(text)))
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '/' | '(' | ')' | ';' | '|'))
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The keys a profile must all hold to match a skill chip: the chip itself, or every run of
/// 4 tokens of a longer one, which no profile holds whole. Empty when nothing of it is left.
pub fn chip_keys(text: &str) -> Vec<String> {
    let tokens = tokens(text);
    if tokens.is_empty() {
        return Vec::new();
    }
    tokens
        .windows(tokens.len().min(MAX_KEY_TOKENS))
        .map(|run| run.join(" "))
        .collect()
}

/// Every contiguous run of 1 to 4 tokens of a skill name.
pub fn skill_keys_of(name: &str) -> Vec<String> {
    let tokens = tokens(name);
    (1..=MAX_KEY_TOKENS)
        .flat_map(|length| tokens.windows(length).map(|run| run.join(" ")))
        .collect()
}

/// The keys of a profile: de-duplicated, sorted and bounded.
pub(super) fn profile_skill_keys<'a>(names: impl Iterator<Item = &'a str>) -> Vec<String> {
    let keys: BTreeSet<String> = names.flat_map(skill_keys_of).collect();
    keys.into_iter().take(MAX_PROFILE_SKILL_KEYS).collect()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    /// The committed vectors of spec §6.4.
    #[test]
    fn the_committed_vectors_hold() {
        for (chip, skill, matches) in [
            ("java", "Java 17", true),
            ("java", "JavaScript", false),
            ("c++", "C++ (Modern)", true),
            ("c#", "C# / .NET", true),
            (".net", "C# / .NET", true),
            ("machine learning", "Applied Machine Learning", true),
            ("machine learning", "Machine-Learning Ops", false),
            ("go", "Go", true),
            ("go", "Google Cloud", false),
            ("java 17", "Java 21", true),
            ("SQL e modelagem de dados", "SQL e modelagem de dados", true),
            ("SQL e modelagem de dados", "modelagem de dados", false),
            (
                "SQL e modelagem de dados",
                "SQL e modelagem de processos",
                false,
            ),
        ] {
            let held = skill_keys_of(skill);
            let asked = chip_keys(chip);
            assert!(!asked.is_empty(), "{chip}");
            assert_eq!(
                asked.iter().all(|key| held.contains(key)),
                matches,
                "{chip} / {skill}"
            );
        }
        assert!(chip_keys(" 2024 ").is_empty());
    }

    proptest! {
        #[test]
        fn a_chip_of_the_same_tokens_matches(
            tokens in prop::collection::vec("[a-z+#.]{1,6}", 1..12),
            from in 0_usize..12,
            length in 1_usize..=11,
        ) {
            let from = from % tokens.len();
            let to = tokens.len().min(from + length);
            let asked = chip_keys(&tokens[from..to].join(" "));
            let held = skill_keys_of(&tokens.join(" / "));
            prop_assert!(!asked.is_empty());
            prop_assert!(asked.iter().all(|key| held.contains(key)));
        }
    }
}
