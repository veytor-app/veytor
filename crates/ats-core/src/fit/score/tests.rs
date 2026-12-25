use super::*;
use crate::fit::MatchWeights;

fn settings(
    overall: u8,
    recent: u8,
    seniority: u8,
    level: Option<SeniorityLevel>,
) -> MatchSettings {
    MatchSettings {
        weights: MatchWeights {
            overall_skill: overall,
            recent_skill: recent,
            seniority,
        },
        recency_window_months: 36,
        seniority_level: level,
    }
}

fn month(text: &str) -> Month {
    Month::parse(text).expect("a month")
}

fn criterion(id: u128, weight: u8, similarities: &[(u16, u16)]) -> CriterionSimilarities {
    CriterionSimilarities {
        criterion_id: Uuid::from_u128(id),
        weight,
        similarities: similarities.to_vec(),
    }
}

fn evidence(last_used: &[Option<&str>], experience_months: u32) -> Evidence {
    Evidence {
        skills: last_used
            .iter()
            .enumerate()
            .map(|(index, used)| SkillUse {
                index: index as u16,
                last_used: used.map(month),
            })
            .collect(),
        experience_months,
        received_on: month("2026-12"),
    }
}

#[test]
fn similarity_maps_the_cosine_band_to_per_mille() {
    for (cosine, sim) in [
        (-1.0, 0),
        (0.30, 0),
        (0.575, 500),
        (0.85, 1000),
        (1.0, 1000),
        (f64::NAN, 0),
        (f64::INFINITY, 0),
    ] {
        assert_eq!(similarity_per_mille(cosine), sim, "{cosine}");
    }
}

#[test]
fn recency_counts_fully_inside_the_window_and_fades_over_two_more() {
    assert_eq!(recency_factor(0, 36), 1000);
    assert_eq!(recency_factor(36, 36), 1000);
    assert_eq!(recency_factor(37, 36), 987);
    assert_eq!(recency_factor(72, 36), 500);
    assert_eq!(recency_factor(108, 36), 0);
    assert_eq!(recency_factor(u32::MAX, 36), 0);
}

#[test]
fn a_score_combines_the_three_subscores() {
    // Criterion 1 is best met by an old skill, criterion 2 by a current one.
    let evidence = evidence(&[Some("2020-12"), Some("2026-12"), None], 30);
    let result = score(
        &settings(40, 40, 20, Some(SeniorityLevel::Senior)),
        &evidence,
        &[
            criterion(2, 40, &[(1, 800)]),
            criterion(1, 60, &[(0, 900), (1, 300), (2, 900)]),
        ],
    )
    .expect("a score");
    // 60 × 900 + 40 × 800.
    assert_eq!(result.overall_skill_sim, 860);
    // Skill 0 is 72 months old: 900 × 500 = 450, above 300. 60 × 450 + 40 × 800.
    assert_eq!(result.recent_skill_sim, 590);
    assert_eq!(result.seniority_fit, Some(500));
    // 40 × 860 + 40 × 590 + 20 × 500 = 68,000.
    assert_eq!(result.fit_raw, 680);
    assert_eq!((result.score_halves, result.score_100()), (7, 70));
    assert_eq!(result.tier(), FitTier::Medium);
    assert_eq!(
        result.details[0],
        CriterionDetail {
            criterion_id: Uuid::from_u128(1),
            // Skills 0 and 2 tie; the first in the profile wins.
            best_skill_index: Some(0),
            best_recent_skill_index: Some(0),
            similarity: 900,
            recency_factor: 500,
            months_since_used: Some(72),
        }
    );
}

#[test]
fn a_profile_without_skills_scores_zero_and_names_none() {
    let result = score(
        &settings(50, 50, 0, None),
        &evidence(&[], 0),
        &[criterion(1, 100, &[])],
    )
    .expect("a score");
    assert_eq!((result.fit_raw, result.score_halves), (0, 0));
    assert_eq!(result.details[0].best_skill_index, None);
    assert_eq!(result.seniority_fit, None);
}

#[test]
fn entry_level_asks_for_no_experience_and_more_than_asked_never_lowers() {
    for (level, months, fit) in [
        (SeniorityLevel::Entry, 0, 1000),
        (SeniorityLevel::Junior, 6, 500),
        (SeniorityLevel::Lead, 500, 1000),
    ] {
        let result = score(
            &settings(0, 0, 100, Some(level)),
            &evidence(&[], months),
            &[criterion(1, 100, &[])],
        )
        .expect("a score");
        assert_eq!(result.seniority_fit, Some(fit));
    }
}

#[test]
fn no_used_component_gives_no_score() {
    assert_eq!(combine(&settings(0, 0, 100, None), 900, 900, None), None);
}

#[test]
fn the_criteria_digest_covers_each_member_and_not_the_order() {
    let one = Criterion {
        id: Uuid::from_u128(1),
        name: "Rust".to_owned(),
        description: String::new(),
        weight: 60,
        must_have: false,
    };
    let two = Criterion {
        id: Uuid::from_u128(2),
        name: "SQL".to_owned(),
        weight: 40,
        ..one.clone()
    };
    let digest = criteria_digest(&[one.clone(), two.clone()]);
    assert_eq!(digest, criteria_digest(&[two.clone(), one.clone()]));
    for changed in [
        Criterion {
            name: "Go".to_owned(),
            ..one.clone()
        },
        Criterion {
            weight: 59,
            ..one.clone()
        },
        Criterion {
            must_have: true,
            ..one.clone()
        },
        Criterion {
            id: Uuid::from_u128(3),
            ..one.clone()
        },
    ] {
        assert_ne!(digest, criteria_digest(&[changed, two.clone()]));
    }
}
