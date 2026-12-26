//! The match score against the in-memory reference (resume matching spec §6.7; ADR 0016 A5), in
//! the two steps of the spec: the PostgreSQL cosine within one per mille, and everything after the
//! similarities byte for byte.

use ats_core::db;
use ats_core::fit::score::{self, CriterionSimilarities, Evidence, SkillUse, similarity_per_mille};
use ats_core::fit::{MatchSettings, MatchWeights, SeniorityLevel};
use ats_core::resumes::profile::Month;
use ats_core::testing::TestDatabase;
use ats_diff_oracle::fit::{
    ReferenceCriterion, ReferenceInMemoryScorer, ReferenceSettings, ReferenceSkill, cosine,
    similarity, similarity_position,
};
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use uuid::Uuid;

/// The month every document of these tests was received, 2026-12.
const RECEIVED: i64 = 2026 * 12 + 11;

fn month(number: i64) -> Month {
    Month::new((number / 12) as u16, (number % 12 + 1) as u8).expect("a month")
}

#[derive(Debug, Clone)]
struct Case {
    weights: (u8, u8),
    window: u8,
    level: Option<SeniorityLevel>,
    experience: u32,
    /// Months before receipt each skill was last used.
    skills: Vec<Option<i64>>,
    /// Weight and one similarity per skill.
    criteria: Vec<(u8, Vec<u16>)>,
}

impl Case {
    fn settings(&self) -> MatchSettings {
        let (overall, recent) = self.weights;
        MatchSettings {
            weights: MatchWeights {
                overall_skill: overall,
                recent_skill: recent,
                seniority: 100 - overall - recent,
            },
            recency_window_months: self.window,
            seniority_level: self.level,
        }
    }

    fn evidence(&self) -> Evidence {
        Evidence {
            skills: self
                .skills
                .iter()
                .enumerate()
                .map(|(index, ago)| SkillUse {
                    index: index as u16,
                    last_used: ago.map(|ago| month(RECEIVED - ago)),
                })
                .collect(),
            experience_months: self.experience,
            received_on: month(RECEIVED),
        }
    }

    fn criteria(&self) -> Vec<CriterionSimilarities> {
        self.criteria
            .iter()
            .enumerate()
            .map(|(id, (weight, sims))| CriterionSimilarities {
                criterion_id: Uuid::from_u128(id as u128),
                weight: *weight,
                similarities: sims
                    .iter()
                    .enumerate()
                    .map(|(index, &sim)| (index as u16, sim))
                    .collect(),
            })
            .collect()
    }

    fn product(&self) -> Option<score::Score> {
        score::score(&self.settings(), &self.evidence(), &self.criteria())
    }
}

fn level() -> impl Strategy<Value = Option<SeniorityLevel>> {
    prop_oneof![
        Just(None),
        Just(Some(SeniorityLevel::Entry)),
        Just(Some(SeniorityLevel::Junior)),
        Just(Some(SeniorityLevel::Mid)),
        Just(Some(SeniorityLevel::Senior)),
        Just(Some(SeniorityLevel::Lead)),
    ]
}

fn case() -> impl Strategy<Value = Case> {
    (0_usize..8, 1_usize..6).prop_flat_map(|(skills, criteria)| {
        (
            (0_u8..=100).prop_flat_map(|overall| (Just(overall), 0..=100 - overall)),
            12_u8..=60,
            level(),
            0_u32..200,
            prop::collection::vec(prop::option::of(0_i64..200), skills),
            prop::collection::vec(
                (0_u8..=100, prop::collection::vec(0_u16..=1000, skills)),
                criteria,
            ),
        )
            .prop_map(
                |(weights, window, level, experience, skills, mut criteria)| {
                    // Criteria weights sum to 100.
                    let mut left = 100_u8;
                    let last = criteria.len() - 1;
                    for (index, (weight, _)) in criteria.iter_mut().enumerate() {
                        *weight = if index == last {
                            left
                        } else {
                            (*weight).min(left)
                        };
                        left -= *weight;
                    }
                    Case {
                        weights,
                        window,
                        level,
                        experience,
                        skills,
                        criteria,
                    }
                },
            )
    })
}

proptest! {
    #![proptest_config(Config { cases: 512, ..Config::default() })]

    #[test]
    fn the_arithmetic_equals_the_reference(case in case()) {
        let settings = case.settings();
        let reference = ReferenceInMemoryScorer::score(
            &ReferenceSettings {
                overall_weight: settings.weights.overall_skill.into(),
                recent_weight: settings.weights.recent_skill.into(),
                seniority_weight: settings.weights.seniority.into(),
                window_months: case.window.into(),
                min_years: case.level.map(SeniorityLevel::min_years),
            },
            RECEIVED,
            case.experience,
            &case.skills.iter()
                .map(|ago| ReferenceSkill { last_used: ago.map(|ago| RECEIVED - ago) })
                .collect::<Vec<_>>(),
            &case.criteria.iter()
                .map(|(weight, sims)| ReferenceCriterion {
                    weight: (*weight).into(),
                    similarities: sims.iter().map(|&sim| sim.into()).collect(),
                })
                .collect::<Vec<_>>(),
        );
        let product = case.product().map(|score| ats_diff_oracle::fit::ReferenceScore {
            overall_skill_sim: score.overall_skill_sim.into(),
            recent_skill_sim: score.recent_skill_sim.into(),
            seniority_fit: score.seniority_fit.map(u32::from),
            fit_raw: score.fit_raw.into(),
            score_halves: score.score_halves.into(),
            tier: score.tier().as_str(),
        });
        prop_assert_eq!(product, reference);
    }

    #[test]
    fn evaluating_again_and_in_any_order_gives_the_same_score(case in case()) {
        let first = case.product();
        let mut evidence = case.evidence();
        evidence.skills.reverse();
        let mut criteria = case.criteria();
        criteria.reverse();
        for criterion in &mut criteria {
            criterion.similarities.reverse();
        }
        prop_assert_eq!(&first, &score::score(&case.settings(), &evidence, &criteria));
        prop_assert_eq!(first, case.product());
    }

    #[test]
    fn every_value_stays_in_its_range(case in case()) {
        if let Some(score) = case.product() {
            prop_assert!(score.overall_skill_sim <= 1000);
            prop_assert!(score.recent_skill_sim <= score.overall_skill_sim);
            prop_assert!(score.seniority_fit.is_none_or(|fit| fit <= 1000));
            prop_assert!(score.fit_raw <= 1000);
            prop_assert!(score.score_halves <= 10);
        }
    }

    #[test]
    fn a_weight_of_zero_never_counts_and_raising_one_moves_towards_it(
        overall in 0_u16..=1000,
        recent in 0_u16..=1000,
        seniority in 0_u16..=1000,
        weights in (0_u8..=20, 0_u8..=20, 0_u8..=20),
        raise in 1_u8..=4,
    ) {
        let settings = |overall_skill, recent_skill, seniority| MatchSettings {
            weights: MatchWeights { overall_skill, recent_skill, seniority },
            recency_window_months: 36,
            seniority_level: Some(SeniorityLevel::Mid),
        };
        let fit = |settings: MatchSettings, recent| {
            score::combine(&settings, overall, recent, Some(seniority)).map(|(raw, _)| raw)
        };
        let (a, b, c) = weights;
        prop_assert_eq!(fit(settings(a, 0, c), recent), fit(settings(a, 0, c), 1000 - recent));
        // The other components keep their ratio while the first one's weight grows.
        if let (Some(before), Some(after)) = (
            fit(settings(a, b, c), recent),
            fit(settings(a.saturating_mul(raise), b, c), recent),
        ) {
            prop_assert!(
                after.abs_diff(overall) <= before.abs_diff(overall) + 1,
                "{before} -> {after} away from {overall}"
            );
        }
    }

    #[test]
    fn an_older_use_never_scores_higher(
        window in 12_u8..=60,
        sim in 1_u16..=1000,
        recent_weight in 1_u8..=100,
    ) {
        let case = |ago| Case {
            weights: (100 - recent_weight, recent_weight),
            window,
            level: None,
            experience: 0,
            skills: vec![Some(ago)],
            criteria: vec![(100, vec![sim])],
        };
        let (near, far) = (case(12).product().unwrap(), case(84).product().unwrap());
        let window = u32::from(window);
        prop_assert!(score::recency_factor(84, window) < score::recency_factor(12, window));
        let (near_rc, far_rc) = (near.recent_skill_sim, far.recent_skill_sim);
        prop_assert!(far_rc <= near_rc);
        let lost = u32::from(sim) * u32::from(1000 - score::recency_factor(84, window));
        if lost >= 1000 {
            prop_assert!(far_rc < near_rc);
        }
        prop_assert!(far.fit_raw <= near.fit_raw);
        prop_assert!(far.score_halves <= near.score_halves);
    }
}

#[test]
fn the_database_cosine_gives_the_reference_similarity_within_one_per_mille() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (_database, pool) = runtime.block_on(async {
        let database = TestDatabase::create().await;
        let pool = db::connect(&database.settings()).await.expect("connect");
        db::migrate(&pool).await.expect("migrate");
        (database, pool)
    });
    let vectors = (1_usize..32).prop_flat_map(|dimensions| {
        let vector = prop::collection::vec(prop_oneof![Just(0.0_f32), -1.0_f32..1.0], dimensions);
        (vector.clone(), vector)
    });
    let check = |a: &[f32], b: &[f32]| {
        let text = |v: &[f32]| {
            let values: Vec<String> = v.iter().map(f32::to_string).collect();
            format!("[{}]", values.join(","))
        };
        let database: f64 = runtime.block_on(async {
            sqlx::query_scalar("SELECT 1 - ($1::vector <=> $2::vector)")
                .bind(text(a))
                .bind(text(b))
                .fetch_one(&pool)
                .await
                .expect("the cosine")
        });
        let reference = cosine(a, b);
        // A sample on a rounding boundary can go either way (ADR 0016 A5).
        let position = similarity_position(reference);
        if (position.fract().abs() - 0.5).abs() < 1e-3 {
            return Ok(());
        }
        let product = u32::from(similarity_per_mille(database));
        prop_assert!(
            product.abs_diff(similarity(reference)) <= 1,
            "{database} {reference}"
        );
        Ok(())
    };
    let mut runner = TestRunner::new(Config {
        cases: 256,
        ..Config::default()
    });
    runner
        .run(&vectors, |(a, b)| check(&a, &b))
        .expect("parity");
    // A zero vector matches nothing.
    check(&[0.0, 0.0], &[1.0, 0.0]).expect("zero");
    assert_eq!(similarity(cosine(&[0.0], &[1.0])), 0);
}
