//! `ReferenceInMemoryHybridSearcher` (talent pool search spec §6.8): the talent search over an
//! in-memory pool, written apart from the SQL it checks. It takes what the statement reads, and,
//! for the full-text branch, the `ts_rank_cd` PostgreSQL returned: PostgreSQL's text search is
//! not the subject of this oracle. It depends on no code it checks (ADR 0012 §4): when a consent is
//! active, eligibility, the filters, the cosine, the Haversine distance, the two branches, the
//! fusion, the order and every constant are its own.

use jiff::Timestamp;
use uuid::Uuid;

/// The constant of Reciprocal Rank Fusion (spec §6.5).
pub const RRF_K: i64 = 60;
/// The most candidates a branch ranks.
pub const BRANCH_DEPTH: usize = 200;
/// The most candidates a result holds.
pub const MAX_RESULTS: usize = 200;
pub const EARTH_RADIUS_KM: f64 = 6371.0088;

/// The two purposes a talent pool profile needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    TalentPool,
    AiScoring,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Granted,
    Withdrawn,
    Expired,
}

/// One row of the consent ledger.
#[derive(Debug, Clone)]
pub struct ConsentRow {
    /// The grant ID, which a profile holds.
    pub id: Uuid,
    pub purpose: Purpose,
    pub action: Action,
    pub notice_version: u32,
    pub expires_at: Option<Timestamp>,
    pub occurred_at: Timestamp,
}

#[derive(Debug, Clone)]
pub struct Candidate {
    pub id: Uuid,
    pub anonymized: bool,
    pub erasure_scheduled: bool,
    /// Every ledger row of the candidate, in any order.
    pub ledger: Vec<ConsentRow>,
    pub desired_pay: Option<DesiredPay>,
    pub desired_contract_types: Vec<String>,
    pub profile: Option<Profile>,
}

#[derive(Debug, Clone)]
pub struct DesiredPay {
    pub min_cents: i64,
    pub currency: String,
    /// How many of the stated periods make a year.
    pub periods_per_year: i64,
}

#[derive(Debug, Clone)]
pub struct Profile {
    /// The grants the profile was built under.
    pub talent_pool_grant: Uuid,
    pub ai_scoring_grant: Uuid,
    pub skill_keys: Vec<String>,
    pub experience_months: i32,
    pub country_code: Option<String>,
    /// Latitude and longitude.
    pub point: Option<(f64, f64)>,
    pub embedding: Option<Embedding>,
    /// What `ts_rank_cd` returned for the query's words; `None` when they do not match.
    pub text_score: Option<f32>,
}

#[derive(Debug, Clone)]
pub struct Embedding {
    pub config_digest: String,
    pub vector: Vec<f32>,
}

/// The pay ceiling of a search.
#[derive(Debug, Clone)]
pub struct PayCeiling {
    pub max_cents: i64,
    pub currency: String,
    pub periods_per_year: i64,
}

#[derive(Debug, Clone, Default)]
pub struct Filters {
    pub skill_keys: Vec<String>,
    pub min_years: Option<i32>,
    pub max_years: Option<i32>,
    pub country_code: Option<String>,
    /// A centre (latitude, longitude) and a radius in kilometres.
    pub within: Option<((f64, f64), f64)>,
    pub pay: Option<PayCeiling>,
    pub contract_types: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Query {
    /// The instant consent is judged at.
    pub now: Timestamp,
    /// The pack's minimum notice version of `talent_pool` and of `ai_scoring`.
    pub min_notice_versions: [u32; 2],
    pub filters: Filters,
    /// Whether the query has words for the full-text branch.
    pub has_text: bool,
    pub vector: Option<Embedding>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub id: Uuid,
    /// `k1` of the order: the fused score, or the months of experience without a branch.
    pub k1: i64,
    pub k2: i64,
    pub semantic_rank: Option<u32>,
    /// The cosine distance to the query, of a candidate the semantic branch ranks.
    pub distance: Option<f64>,
    pub text_rank: Option<u32>,
}

/// The fused score and the best branch rank of a candidate (spec §6.5).
pub fn fuse(semantic: Option<u32>, text: Option<u32>) -> (i64, i64) {
    let part = |rank: Option<u32>| rank.map_or(0, |r| 1_000_000_000 / (RRF_K + i64::from(r)));
    let best = semantic.into_iter().chain(text).min().unwrap_or_default();
    (part(semantic) + part(text), i64::from(best))
}

/// Whether the candidate is in the talent pool at `query.now`, under the grants of its profile.
pub fn in_pool(candidate: &Candidate, query: &Query) -> bool {
    let Some(profile) = &candidate.profile else {
        return false;
    };
    if candidate.anonymized || candidate.erasure_scheduled {
        return false;
    }
    let purposes = [
        (Purpose::TalentPool, profile.talent_pool_grant),
        (Purpose::AiScoring, profile.ai_scoring_grant),
    ];
    purposes
        .into_iter()
        .zip(query.min_notice_versions)
        .all(|((purpose, grant), min_version)| {
            let latest = candidate
                .ledger
                .iter()
                .filter(|row| row.purpose == purpose)
                .max_by_key(|row| row.occurred_at);
            latest.is_some_and(|row| {
                row.id == grant
                    && row.action == Action::Granted
                    && row.expires_at.is_none_or(|expiry| expiry > query.now)
                    && row.notice_version >= min_version
            })
        })
}

/// Great-circle distance in kilometres.
pub fn haversine_km(from: (f64, f64), to: (f64, f64)) -> f64 {
    let (lat_a, lat_b) = (from.0.to_radians(), to.0.to_radians());
    let half = |angle: f64| (angle / 2.0).sin().powi(2);
    let chord =
        half(lat_b - lat_a) + lat_a.cos() * lat_b.cos() * half((to.1 - from.1).to_radians());
    2.0 * EARTH_RADIUS_KM * chord.min(1.0).sqrt().asin()
}

/// Whether the candidate's profile passes every filter (spec §6.3).
pub fn passes(candidate: &Candidate, filters: &Filters) -> bool {
    let Some(profile) = &candidate.profile else {
        return false;
    };
    let skills = filters
        .skill_keys
        .iter()
        .all(|key| profile.skill_keys.contains(key));
    let months = i64::from(profile.experience_months);
    let experience = filters
        .min_years
        .is_none_or(|years| months >= 12 * i64::from(years))
        && filters
            .max_years
            .is_none_or(|years| months < 12 * (i64::from(years) + 1));
    let country = filters
        .country_code
        .as_ref()
        .is_none_or(|wanted| profile.country_code.as_ref() == Some(wanted));
    let near = filters.within.is_none_or(|(centre, radius)| {
        profile
            .point
            .is_some_and(|point| haversine_km(centre, point) <= radius)
    });
    let pay = filters.pay.as_ref().is_none_or(|ceiling| {
        candidate.desired_pay.as_ref().is_none_or(|stated| {
            stated.currency == ceiling.currency
                && stated.min_cents * stated.periods_per_year
                    <= ceiling.max_cents * ceiling.periods_per_year
        })
    });
    let contract = filters.contract_types.is_empty()
        || candidate.desired_contract_types.is_empty()
        || candidate
            .desired_contract_types
            .iter()
            .any(|kind| filters.contract_types.contains(kind));
    skills && experience && country && near && pay && contract
}

fn cosine_distance(a: &[f32], b: &[f32]) -> f64 {
    let dot = |x: &[f32], y: &[f32]| -> f64 {
        x.iter()
            .zip(y)
            .map(|(x, y)| f64::from(*x) * f64::from(*y))
            .sum()
    };
    1.0 - dot(a, b) / (dot(a, a) * dot(b, b)).sqrt()
}

/// The reference of the hybrid search.
#[derive(Debug, Clone, Default)]
pub struct ReferenceInMemoryHybridSearcher {
    pub pool: Vec<Candidate>,
}

impl ReferenceInMemoryHybridSearcher {
    /// The full ordered result, at most 200 candidates.
    pub fn search(&self, query: &Query) -> Vec<Found> {
        let eligible: Vec<(&Candidate, &Profile)> = self
            .pool
            .iter()
            .filter(|c| in_pool(c, query) && passes(c, &query.filters))
            .filter_map(|c| Some((c, c.profile.as_ref()?)))
            .collect();

        let mut result: Vec<Found> = if !query.has_text && query.vector.is_none() {
            eligible
                .iter()
                .map(|(c, profile)| Found {
                    id: c.id,
                    k1: i64::from(profile.experience_months),
                    k2: 0,
                    semantic_rank: None,
                    distance: None,
                    text_rank: None,
                })
                .collect()
        } else {
            let mut nearest: Vec<(f64, Uuid)> = eligible
                .iter()
                .filter_map(|(c, profile)| {
                    let asked = query.vector.as_ref()?;
                    let stored = profile.embedding.as_ref()?;
                    (stored.config_digest == asked.config_digest
                        && stored.vector.len() == asked.vector.len())
                    .then(|| (cosine_distance(&stored.vector, &asked.vector), c.id))
                })
                .collect();
            nearest.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            let mut matching: Vec<(f32, Uuid)> = eligible
                .iter()
                .filter(|_| query.has_text)
                .filter_map(|(c, profile)| Some((profile.text_score?, c.id)))
                .collect();
            matching.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));

            let rank = |ids: Vec<Uuid>, id: Uuid| {
                ids.iter()
                    .position(|other| *other == id)
                    .and_then(|at| u32::try_from(at + 1).ok())
            };
            let semantic: Vec<Uuid> = nearest.iter().take(BRANCH_DEPTH).map(|n| n.1).collect();
            let text: Vec<Uuid> = matching.iter().take(BRANCH_DEPTH).map(|m| m.1).collect();
            eligible
                .iter()
                .filter_map(|(c, _)| {
                    let semantic_rank = rank(semantic.clone(), c.id);
                    let text_rank = rank(text.clone(), c.id);
                    (semantic_rank.is_some() || text_rank.is_some()).then(|| {
                        let (k1, k2) = fuse(semantic_rank, text_rank);
                        Found {
                            id: c.id,
                            k1,
                            k2,
                            semantic_rank,
                            distance: semantic_rank
                                .and_then(|_| nearest.iter().find(|n| n.1 == c.id).map(|n| n.0)),
                            text_rank,
                        }
                    })
                })
                .collect()
        };
        sort(&mut result);
        result.truncate(MAX_RESULTS);
        result
    }
}

/// The order of spec §6.5.
pub fn sort(result: &mut [Found]) {
    result.sort_by(|a, b| b.k1.cmp(&a.k1).then(a.k2.cmp(&b.k2)).then(a.id.cmp(&b.id)));
}
