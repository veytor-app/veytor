//! `ReferenceInMemoryScorer`: resume matching spec §6.7 written again from the text, in memory and
//! with its own cosine, for differential tests against the product's arithmetic. It shares no code
//! with the product on purpose.

/// The month of a date as `year * 12 + month`.
pub type MonthNumber = i64;

#[derive(Debug, Clone)]
pub struct ReferenceSkill {
    pub last_used: Option<MonthNumber>,
}

#[derive(Debug, Clone)]
pub struct ReferenceCriterion {
    pub weight: u32,
    /// The similarity to each skill, per mille, in skill order.
    pub similarities: Vec<u32>,
}

#[derive(Debug, Clone, Copy)]
pub struct ReferenceSettings {
    pub overall_weight: u32,
    pub recent_weight: u32,
    pub seniority_weight: u32,
    pub window_months: i64,
    /// `None` when the job has no seniority level.
    pub min_years: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReferenceScore {
    pub overall_skill_sim: u32,
    pub recent_skill_sim: u32,
    pub seniority_fit: Option<u32>,
    pub fit_raw: u32,
    pub score_halves: u32,
    pub tier: &'static str,
}

/// The cosine of two vectors in `f64`; NaN for a zero vector.
#[must_use]
pub fn cosine(a: &[f32], b: &[f32]) -> f64 {
    let dot = |x: &[f32], y: &[f32]| -> f64 {
        x.iter()
            .zip(y)
            .map(|(&x, &y)| f64::from(x) * f64::from(y))
            .sum()
    };
    dot(a, b) / (dot(a, a).sqrt() * dot(b, b).sqrt())
}

/// The position of a cosine on the per mille scale before rounding and clamping.
#[must_use]
pub fn similarity_position(cosine: f64) -> f64 {
    (cosine - 0.30) / 0.55 * 1000.0
}

#[must_use]
pub fn similarity(cosine: f64) -> u32 {
    if cosine.is_finite() {
        similarity_position(cosine).round().clamp(0.0, 1000.0) as u32
    } else {
        0
    }
}

pub struct ReferenceInMemoryScorer;

impl ReferenceInMemoryScorer {
    /// `r(s)` for a skill used at `used`, seen from `received`.
    #[must_use]
    pub fn recency(used: Option<MonthNumber>, received: MonthNumber, window: i64) -> u32 {
        let Some(used) = used else { return 0 };
        let months = (received - used).max(0);
        if months <= window {
            return 1000;
        }
        (1000 - (1000 * (months - window)).div_euclid(2 * window)).max(0) as u32
    }

    /// `None` when no component is used.
    #[must_use]
    pub fn score(
        settings: &ReferenceSettings,
        received: MonthNumber,
        experience_months: u32,
        skills: &[ReferenceSkill],
        criteria: &[ReferenceCriterion],
    ) -> Option<ReferenceScore> {
        let half_up = |value: f64| (value + 0.5).floor() as u32;
        let mut overall = 0_u64;
        let mut recent = 0_u64;
        for criterion in criteria {
            let best = criterion.similarities.iter().copied().max().unwrap_or(0);
            let best_recent = criterion
                .similarities
                .iter()
                .zip(skills)
                .map(|(&sim, skill)| {
                    sim * Self::recency(skill.last_used, received, settings.window_months) / 1000
                })
                .max()
                .unwrap_or(0);
            overall += u64::from(criterion.weight) * u64::from(best);
            recent += u64::from(criterion.weight) * u64::from(best_recent);
        }
        let overall_skill_sim = half_up(overall as f64 / 100.0);
        let recent_skill_sim = half_up(recent as f64 / 100.0);
        let seniority_fit = settings.min_years.map(|years| match years {
            0 => 1000,
            years => {
                (1000 * u64::from(experience_months) / (12 * u64::from(years))).min(1000) as u32
            }
        });
        let mut used = vec![
            (settings.overall_weight, overall_skill_sim),
            (settings.recent_weight, recent_skill_sim),
        ];
        used.extend(seniority_fit.map(|fit| (settings.seniority_weight, fit)));
        let total: u32 = used.iter().map(|&(weight, _)| weight).sum();
        if total == 0 {
            return None;
        }
        let sum: u32 = used.iter().map(|&(weight, value)| weight * value).sum();
        let fit_raw = half_up(f64::from(sum) / f64::from(total));
        let score_halves = half_up(f64::from(fit_raw) / 100.0);
        Some(ReferenceScore {
            overall_skill_sim,
            recent_skill_sim,
            seniority_fit,
            fit_raw,
            score_halves,
            tier: if score_halves >= 8 {
                "high"
            } else if score_halves >= 5 {
                "medium"
            } else {
                "low"
            },
        })
    }
}
