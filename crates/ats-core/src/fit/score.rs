//! The score of resume matching spec §§6.6 and 6.7. Every value is an integer per mille once the
//! cosine has crossed [`similarity_per_mille`], so the same inputs give the same score on every
//! machine (ADR 0016 A5).

use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{CriterionDetail, FitTier, MatchSettings, SeniorityLevel};
use crate::jobs::Criterion;
use crate::resumes::ParsedProfile;
use crate::resumes::profile::{Month, experience_months, last_used};

/// A cosine of this or less is no match.
pub const SIMILARITY_FLOOR: f64 = 0.30;
/// A cosine of this or more is a full match.
pub const SIMILARITY_CEILING: f64 = 0.85;

/// `sim(c, s)` of a cosine. A NaN or infinite cosine (a zero-norm vector) is no match.
#[must_use]
pub fn similarity_per_mille(cosine: f64) -> u16 {
    if !cosine.is_finite() {
        return 0;
    }
    let sim = (cosine - SIMILARITY_FLOOR) / (SIMILARITY_CEILING - SIMILARITY_FLOOR) * 1000.0;
    // Clamped first, so the cast is exact.
    sim.round().clamp(0.0, 1000.0) as u16
}

impl SeniorityLevel {
    /// The minimum years of experience the level asks for.
    #[must_use]
    pub fn min_years(self) -> u32 {
        match self {
            Self::Entry => 0,
            Self::Junior => 1,
            Self::Mid => 3,
            Self::Senior => 5,
            Self::Lead => 8,
        }
    }
}

/// One skill as the arithmetic sees it: its position in the profile and when it was last used.
/// A skill with no dated window shows no recent use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkillUse {
    pub index: u16,
    pub last_used: Option<Month>,
}

/// What a profile gives the score, whatever its vectors are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evidence {
    pub skills: Vec<SkillUse>,
    pub experience_months: u32,
    pub received_on: Month,
}

impl Evidence {
    /// The evidence of a normalized profile for the skills at `indexes`, those with a vector.
    #[must_use]
    pub fn of(profile: &ParsedProfile, received_on: Month, indexes: &[u16]) -> Self {
        Self {
            skills: indexes
                .iter()
                .filter_map(|&index| {
                    let skill = profile.skills.get(usize::from(index))?;
                    Some(SkillUse {
                        index,
                        last_used: last_used(skill, received_on),
                    })
                })
                .collect(),
            experience_months: experience_months(profile, received_on),
            received_on,
        }
    }
}

/// One criterion's weight and its similarity to each skill of the evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CriterionSimilarities {
    pub criterion_id: Uuid,
    pub weight: u8,
    /// `(skill index, sim)`. A skill that is absent has similarity 0.
    pub similarities: Vec<(u16, u16)>,
}

/// The result of §6.7.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Score {
    pub overall_skill_sim: u16,
    pub recent_skill_sim: u16,
    pub seniority_fit: Option<u16>,
    pub fit_raw: u16,
    pub score_halves: u8,
    /// Sorted by criterion ID.
    pub details: Vec<CriterionDetail>,
}

impl Score {
    #[must_use]
    pub fn score_100(&self) -> u8 {
        self.score_halves * 10
    }

    #[must_use]
    pub fn tier(&self) -> FitTier {
        tier_of(self.score_100())
    }
}

#[must_use]
pub fn tier_of(score_100: u8) -> FitTier {
    match score_100 {
        80.. => FitTier::High,
        50.. => FitTier::Medium,
        _ => FitTier::Low,
    }
}

/// `numerator / denominator`, rounded half away from zero.
fn round_div(numerator: u64, denominator: u64) -> u64 {
    (2 * numerator + denominator) / (2 * denominator)
}

/// `r(s)` for a skill used `months` ago, with a window of `window` months (§6.7 step 2).
#[must_use]
pub fn recency_factor(months: u32, window: u32) -> u16 {
    if months <= window {
        return 1000;
    }
    let lost = 1000 * u64::from(months - window) / (2 * u64::from(window)).max(1);
    u16::try_from(1000_u64.saturating_sub(lost)).unwrap_or(0)
}

/// §6.7 steps 2 to 6. `None` when no component is used, so nothing divides by zero.
#[must_use]
pub fn score(
    settings: &MatchSettings,
    evidence: &Evidence,
    criteria: &[CriterionSimilarities],
) -> Option<Score> {
    let window = u32::from(settings.recency_window_months);
    // The months since use and `r(s)` of each skill, in index order, so ties take the first.
    let mut skills: Vec<(u16, Option<u32>, u16)> = evidence
        .skills
        .iter()
        .map(|skill| {
            let months = skill
                .last_used
                .map(|used| evidence.received_on.months_since(used));
            let factor = months.map_or(0, |months| recency_factor(months, window));
            (skill.index, months, factor)
        })
        .collect();
    skills.sort_unstable_by_key(|skill| skill.0);

    let mut criteria: Vec<&CriterionSimilarities> = criteria.iter().collect();
    criteria.sort_unstable_by_key(|criterion| criterion.criterion_id);
    let (mut overall, mut recent) = (0_u64, 0_u64);
    let mut details = Vec::with_capacity(criteria.len());
    for criterion in criteria {
        let mut best: Option<(u16, u16)> = None;
        let mut best_recent: Option<(u16, u16, u16, Option<u32>)> = None;
        for &(index, months, factor) in &skills {
            let sim = criterion
                .similarities
                .iter()
                .find(|(skill, _)| *skill == index)
                .map_or(0, |&(_, sim)| sim);
            if best.is_none_or(|(_, held)| sim > held) {
                best = Some((index, sim));
            }
            let weighted = (u32::from(sim) * u32::from(factor) / 1000) as u16;
            if best_recent.is_none_or(|(_, held, ..)| weighted > held) {
                best_recent = Some((index, weighted, factor, months));
            }
        }
        overall += u64::from(criterion.weight) * u64::from(best.map_or(0, |b| b.1));
        recent += u64::from(criterion.weight) * u64::from(best_recent.map_or(0, |b| b.1));
        details.push(CriterionDetail {
            criterion_id: criterion.criterion_id,
            best_skill_index: best.map(|b| b.0),
            best_recent_skill_index: best_recent.map(|b| b.0),
            similarity: best.map_or(0, |b| b.1),
            recency_factor: best_recent.map_or(0, |b| b.2),
            months_since_used: best_recent
                .and_then(|b| b.3)
                .map(|months| u16::try_from(months).unwrap_or(u16::MAX)),
        });
    }
    let overall_skill_sim = per_mille(round_div(overall, 100));
    let recent_skill_sim = per_mille(round_div(recent, 100));
    let seniority_fit = settings.seniority_level.map(|level| {
        let needed = 12 * u64::from(level.min_years());
        (1000 * u64::from(evidence.experience_months))
            .checked_div(needed)
            .map_or(1000, per_mille)
    });
    let (fit_raw, score_halves) =
        combine(settings, overall_skill_sim, recent_skill_sim, seniority_fit)?;
    Some(Score {
        overall_skill_sim,
        recent_skill_sim,
        seniority_fit,
        fit_raw,
        score_halves,
        details,
    })
}

fn per_mille(value: u64) -> u16 {
    u16::try_from(value.min(1000)).unwrap_or(1000)
}

/// §6.7 steps 5 and 6: `fit_raw` and `score_halves` from the subscores. `None` when the used
/// weights sum to zero.
#[must_use]
pub fn combine(
    settings: &MatchSettings,
    overall_skill_sim: u16,
    recent_skill_sim: u16,
    seniority_fit: Option<u16>,
) -> Option<(u16, u8)> {
    let weights = settings.weights;
    let components = [
        (weights.overall_skill, Some(overall_skill_sim)),
        (weights.recent_skill, Some(recent_skill_sim)),
        (weights.seniority, seniority_fit),
    ];
    let (mut sum, mut total) = (0_u64, 0_u64);
    for (weight, subscore) in components {
        if let Some(subscore) = subscore {
            sum += u64::from(weight) * u64::from(subscore);
            total += u64::from(weight);
        }
    }
    if total == 0 {
        return None;
    }
    let fit_raw = per_mille(round_div(sum, total));
    let halves = round_div(u64::from(fit_raw) * 10, 1000);
    Some((fit_raw, u8::try_from(halves).unwrap_or(10)))
}

/// SHA-256 of the job's criteria a score used: IDs, names, weights and must-have, each
/// length-framed, in ID order.
#[must_use]
pub fn criteria_digest(criteria: &[Criterion]) -> [u8; 32] {
    let mut criteria: Vec<&Criterion> = criteria.iter().collect();
    criteria.sort_unstable_by_key(|criterion| criterion.id);
    let mut hasher = Sha256::new();
    hasher.update(b"talvoro.fit-criteria.v1\0");
    for criterion in criteria {
        hasher.update(criterion.id.as_bytes());
        hasher.update((criterion.name.len() as u64).to_be_bytes());
        hasher.update(criterion.name.as_bytes());
        hasher.update([criterion.weight, u8::from(criterion.must_have)]);
    }
    hasher.finalize().into()
}

#[cfg(test)]
mod tests;

/// Known answers of stored or sent digests: a change of the hash libraries must not change them.
#[cfg(test)]
mod known_answers {
    use super::*;

    #[test]
    fn the_criteria_digest_is_fixed() {
        let criteria = [Criterion {
            id: uuid::Uuid::from_u128(1),
            name: "Rust".to_owned(),
            description: String::new(),
            weight: 60,
            must_have: true,
        }];
        assert_eq!(
            hex::encode(criteria_digest(&criteria)),
            "d20da340b13a9308cccc4121d560c82f9e4c4fbb2f62d976d3a07bd11b0fe3ed"
        );
    }
}
