//! The cache key of an explanation (resume-parsing-matching-and-explainability spec §7.9):
//! SHA-256 over a versioned canonical encoding of everything the explanation depends on. Every
//! text carries its length, so no two inputs share an encoding.

use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::jobs::Criterion;

/// The version of the encoding itself.
const ENCODING: &str = "veytor.fit.explain.input/2";

/// What an explanation depends on. Match settings are not here: re-weighting changes the score,
/// not what the resume shows.
#[derive(Clone, Copy)]
pub struct ExplanationInput<'a> {
    pub prompt_version: &'a str,
    pub job_title: &'a str,
    pub job_description: &'a str,
    pub criteria: &'a [Criterion],
    /// `None` until jobs have a calibration.
    pub calibration_version: Option<u32>,
    pub resume_parse_id: Uuid,
    pub source_text_sha256: [u8; 32],
    /// The digest of the embedding configuration the scores are of (ADR 0016 A4), without
    /// dimensions: they are known only from a stored vector.
    pub embedding_configuration: &'a str,
}

fn text(hasher: &mut Sha256, value: &str) {
    hasher.update((value.len() as u64).to_be_bytes());
    hasher.update(value.as_bytes());
}

/// The `input_hash` of `input`. The order of the criteria does not change it.
pub fn explanation_input_hash(input: &ExplanationInput<'_>) -> [u8; 32] {
    let mut hasher = Sha256::new();
    text(&mut hasher, ENCODING);
    text(&mut hasher, input.prompt_version);
    text(&mut hasher, input.job_title);
    text(&mut hasher, input.job_description);
    let mut criteria: Vec<&Criterion> = input.criteria.iter().collect();
    criteria.sort_by_key(|criterion| criterion.id);
    hasher.update((criteria.len() as u64).to_be_bytes());
    for criterion in criteria {
        hasher.update(criterion.id.as_bytes());
        text(&mut hasher, &criterion.name);
        text(&mut hasher, &criterion.description);
        hasher.update([criterion.weight, u8::from(criterion.must_have)]);
    }
    match input.calibration_version {
        None => hasher.update([0]),
        Some(version) => {
            hasher.update([1]);
            hasher.update(version.to_be_bytes());
        }
    }
    hasher.update(input.resume_parse_id.as_bytes());
    hasher.update(input.source_text_sha256);
    text(&mut hasher, input.embedding_configuration);
    hasher.finalize().into()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn hash(title: &str, description: &str, criteria: &[Criterion]) -> [u8; 32] {
        explanation_input_hash(&ExplanationInput {
            prompt_version: "p1",
            job_title: title,
            job_description: description,
            criteria,
            calibration_version: None,
            resume_parse_id: Uuid::nil(),
            source_text_sha256: [0; 32],
            embedding_configuration: "c1",
        })
    }

    fn criterion(name: &str, description: &str) -> Criterion {
        Criterion {
            id: Uuid::from_u128(1),
            name: name.to_owned(),
            description: description.to_owned(),
            weight: 60,
            must_have: false,
        }
    }

    #[test]
    fn every_member_changes_the_hash() {
        let criteria = [criterion("Rust", "Services")];
        let base = ExplanationInput {
            prompt_version: "p1",
            job_title: "Engineer",
            job_description: "Builds",
            criteria: &criteria,
            calibration_version: None,
            resume_parse_id: Uuid::nil(),
            source_text_sha256: [0; 32],
            embedding_configuration: "c1",
        };
        let changed_criteria: Vec<[Criterion; 1]> = [
            |c: &mut Criterion| c.id = Uuid::from_u128(2),
            |c: &mut Criterion| c.name.push('x'),
            |c: &mut Criterion| c.description.push('x'),
            |c: &mut Criterion| c.weight = 61,
            |c: &mut Criterion| c.must_have = true,
        ]
        .map(|change| {
            let mut changed = criteria.clone();
            change(&mut changed[0]);
            changed
        })
        .into();
        let mut inputs = vec![
            base,
            ExplanationInput {
                prompt_version: "p2",
                ..base
            },
            ExplanationInput {
                job_title: "Engineers",
                ..base
            },
            ExplanationInput {
                job_description: "Built",
                ..base
            },
            ExplanationInput {
                criteria: &[],
                ..base
            },
            ExplanationInput {
                calibration_version: Some(0),
                ..base
            },
            ExplanationInput {
                resume_parse_id: Uuid::from_u128(1),
                ..base
            },
            ExplanationInput {
                source_text_sha256: [1; 32],
                ..base
            },
            ExplanationInput {
                embedding_configuration: "c2",
                ..base
            },
        ];
        inputs.extend(
            changed_criteria
                .iter()
                .map(|criteria| ExplanationInput { criteria, ..base }),
        );
        let hashes: std::collections::HashSet<_> =
            inputs.iter().map(explanation_input_hash).collect();
        assert_eq!(hashes.len(), inputs.len());
    }

    #[test]
    fn the_order_of_the_criteria_is_not_part_of_the_input() {
        let first = criterion("Rust", "");
        let second = Criterion {
            id: Uuid::from_u128(2),
            ..criterion("SQL", "")
        };
        assert_eq!(
            hash("t", "d", &[first.clone(), second.clone()]),
            hash("t", "d", &[second, first])
        );
    }

    proptest! {
        #[test]
        fn fields_that_join_to_the_same_text_give_different_hashes(
            joined in "\\PC{1,30}", at in any::<(prop::sample::Index, prop::sample::Index)>(),
        ) {
            let cuts: Vec<usize> = joined
                .char_indices()
                .map(|(byte, _)| byte)
                .chain([joined.len()])
                .collect();
            // Two different places to cut the same text in two.
            let first = at.0.index(cuts.len());
            let second = (first + 1 + at.1.index(cuts.len() - 1)) % cuts.len();
            let (a, b) = (cuts[first], cuts[second]);
            let split = |cut: usize| joined.split_at(cut);
            prop_assert_ne!(hash(split(a).0, split(a).1, &[]), hash(split(b).0, split(b).1, &[]));
            let named = |cut: usize| [criterion(split(cut).0, split(cut).1)];
            prop_assert_ne!(hash("t", "d", &named(a)), hash("t", "d", &named(b)));
        }
    }
}

/// Known answers of stored or sent digests: a change of the hash libraries must not change them.
#[cfg(test)]
mod known_answers {
    use super::*;

    #[test]
    fn the_explanation_input_hash_is_fixed() {
        let criteria = [Criterion {
            id: Uuid::from_u128(1),
            name: "Rust".to_owned(),
            description: "Services".to_owned(),
            weight: 60,
            must_have: false,
        }];
        let input = ExplanationInput {
            prompt_version: "p1",
            job_title: "Engineer",
            job_description: "Builds",
            criteria: &criteria,
            calibration_version: Some(3),
            resume_parse_id: Uuid::from_u128(2),
            source_text_sha256: [5; 32],
            embedding_configuration: "c1",
        };
        assert_eq!(
            hex::encode(explanation_input_hash(&input)),
            "42cf19180eae90c3457a1db3595198f1544436f1b50908ae844fd8dcc0a4ad9d"
        );
    }
}
