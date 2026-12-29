//! One page of a structured talent search (spec §7.2; ADR 0012 sections 3, 6 and 8): the checks
//! of the query, the rate limit, the cursor, the embedding, the budget, and then the guarded
//! page. Only an attempt whose consent guard drops nothing answers, writes the audit rows and
//! seals a cursor. A refused search writes nothing.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::audit_budget;
use super::protected::{ProtectedTerm, only_protected_terms};
use super::query::{self, KeyInQuery, Refusal, ScreenedQuery};
use super::query_embedding::{QueryEmbedding, QueryEmbeddings, QueryRequest};
use super::search::{
    self, Filters, PayCeiling, QueryVector, RRF_K, RankedCandidate, SearchQuery, SortKey,
};
use super::settings::SearchSettings;
use super::skills::{chip_keys, skill_keys_of};
use crate::ai::clock::{self, Clock};
use crate::auth::password_reset::take_window;
use crate::country_packs::{CountryCode, DistanceUnit, Purpose};
use crate::cursor::SealFailed;
use crate::db::DbError;
use crate::geo::{LatLon, PostalGeocoder, distance, from_km};
use crate::ids::{BusinessUnitId, CandidateId, OrganizationId};
use crate::jobs::guardrail::Finding;
use crate::privacy::ai_audit::{
    self, AppendError, ComputedEntry, TalentSearchKind, TalentSearchWeights, Weights,
};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject, TraceId};
use crate::privacy::guard::{ConsentProof, require_active_consents_many};
use crate::repo::candidates::Candidate;
use crate::repo::{self, tenant_sql};
use crate::resumes::ParsedProfile;
use crate::resumes::profile::{Month, experience_months, last_used};
use crate::tenancy::{TenantScope, TenantTx};

/// The searches one user may run in a minute, the lookup by key included.
pub const SEARCHES_PER_MINUTE: i32 = 60;
/// How often a page is computed again when its guard drops a row.
const ATTEMPTS: u32 = 3;

/// The structured filter of a search, already validated. Its serialization is the canonical
/// form that the cursor and the audit input digest bind.
#[derive(Clone, Default, Serialize)]
pub struct SearchFilter {
    pub skills: Vec<String>,
    pub min_years: Option<i32>,
    pub max_years: Option<i32>,
    pub location: Option<LocationFilter>,
    pub compensation: Option<PayFilter>,
    pub contract_types: Vec<String>,
}

#[derive(Clone, Serialize)]
pub struct LocationFilter {
    pub country_code: String,
    pub postal_code: Option<String>,
    /// In kilometres; only with a postal code.
    pub radius_km: Option<f64>,
}

#[derive(Clone, Serialize)]
pub struct PayFilter {
    pub max_cents: i64,
    pub currency: String,
    /// The pay periods of the ceiling in a year.
    pub periods_per_year: i64,
}

impl SearchFilter {
    pub fn is_empty(&self) -> bool {
        self.skills.is_empty()
            && self.min_years.is_none()
            && self.max_years.is_none()
            && self.location.is_none()
            && self.compensation.is_none()
            && self.contract_types.is_empty()
    }
}

/// One request. It holds recruiter text, so it has no `Debug`.
pub struct PageRequest<'a> {
    pub organization_id: OrganizationId,
    pub business_unit_id: BusinessUnitId,
    /// The unit's country, whose pack reads the query.
    pub country: CountryCode,
    /// The unit's, in which the audit entries state a distance.
    pub distance_unit: DistanceUnit,
    pub actor: Actor,
    pub semantic_text: &'a str,
    pub filter: &'a SearchFilter,
    pub cursor: Option<&'a str>,
    /// 1 to 50.
    pub limit: u32,
    pub request_id: String,
    pub trace_id: Option<TraceId>,
}

/// Why no page was answered. No variant holds the recruiter's text.
#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    #[error("the query holds an identity key")]
    IdentityKey(Vec<KeyInQuery>),
    #[error("the query holds a blocked phrase")]
    Blocked(Vec<Finding>),
    #[error("the query holds only words for sex or age")]
    OnlyProtectedTerms(Vec<ProtectedTerm>),
    #[error("the search has neither text nor a filter")]
    EmptyQuery,
    #[error("the postal code is not known")]
    PostalCodeUnknown,
    #[error("the cursor does not open")]
    Cursor,
    #[error("too many searches")]
    RateLimited(Duration),
    /// Every attempt met a candidate whose consent changed; the request may be retried.
    #[error("the page could not be built")]
    Busy,
    #[error(transparent)]
    Seal(#[from] SealFailed),
    #[error(transparent)]
    Audit(AppendError),
    #[error(transparent)]
    Database(#[from] DbError),
}

impl From<sqlx::Error> for SearchError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error.into())
    }
}

/// A database error of the append, such as a busy chain head, stays one: it may be retried.
impl From<AppendError> for SearchError {
    fn from(error: AppendError) -> Self {
        match error {
            AppendError::Database(error) => Self::Database(error),
            other => Self::Audit(other),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SemanticUse {
    Used,
    Unavailable,
    NotRequested,
}

/// A candidate's contact fields as stored, before masking.
#[derive(Clone)]
pub struct Contact {
    pub full_name: Option<String>,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub linkedin_url: Option<String>,
    pub country_code: Option<String>,
}

impl Contact {
    pub(super) fn of(candidate: &Candidate) -> Self {
        Self {
            full_name: candidate.full_name.clone(),
            email: candidate.email.clone(),
            phone: candidate.phone.clone(),
            linkedin_url: candidate.linkedin_url.clone(),
            country_code: candidate.country.map(|c| c.as_str().to_owned()),
        }
    }
}

#[derive(Clone)]
pub struct Position {
    pub title: String,
    /// `YYYY-MM`.
    pub start: String,
    pub end: Option<String>,
}

/// A skill chip the profile holds.
#[derive(Clone)]
pub struct MatchedSkill {
    pub chip: String,
    pub skill: String,
    /// `YYYY-MM`.
    pub last_used: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Semantic {
    pub rank: u32,
    /// Cosine similarity per mille.
    pub similarity: u32,
}

/// Why a candidate is in the result, computed from the stored rows with no AI call.
#[derive(Clone)]
pub struct Justification {
    pub semantic: Option<Semantic>,
    pub text_rank: Option<u32>,
    pub matched_skills: Vec<MatchedSkill>,
    pub experience_years: u32,
    /// Only under a radius filter.
    pub distance_km: Option<f64>,
    pub pay_stated: bool,
    pub contract_type_stated: bool,
}

/// What `rediscovery_suggestions.justification` holds: the staff's `MatchJustification` (spec
/// §6.5). Candidate PII and recruiter text. An erased or purged one is `{}`.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StoredJustification {
    pub semantic: Option<Semantic>,
    pub text: Option<AuditTextMatch>,
    pub matched_skills: Vec<StoredMatchedSkill>,
    pub experience_years: u32,
    pub distance: Option<StoredDistance>,
    pub preferences: Option<StoredPreferences>,
}

#[derive(Serialize, Deserialize)]
pub struct StoredMatchedSkill {
    pub chip: String,
    pub skill: String,
    #[serde(default)]
    pub last_used: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct StoredDistance {
    pub value: f64,
    pub unit: String,
}

#[derive(Serialize, Deserialize)]
pub struct StoredPreferences {
    pub pay: String,
    pub contract_type: String,
}

impl StoredJustification {
    /// The form a candidate's export holds: no chip, and no distance, which would come from the
    /// job's postal code.
    pub fn for_export(self) -> AuditMatchJustification {
        let stated = |value: &str| {
            if value == "match" {
                "match"
            } else {
                "not_stated"
            }
        };
        let preferences = self.preferences.as_ref();
        AuditMatchJustification {
            semantic: self.semantic,
            text: self.text,
            matched_skills: self
                .matched_skills
                .into_iter()
                .map(|matched| AuditMatchedSkill {
                    skill: matched.skill,
                    last_used: matched.last_used,
                })
                .collect(),
            experience_years: self.experience_years,
            distance: None,
            preferences: AuditPreferences {
                pay: stated(preferences.map_or("", |p| &p.pay)),
                contract_type: stated(preferences.map_or("", |p| &p.contract_type)),
            },
        }
    }
}

/// A distance as it is shown: one decimal, in the unit of the business unit.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ShownDistance {
    pub value: f64,
    #[serde(serialize_with = "unit_name")]
    pub unit: DistanceUnit,
}

fn unit_name<S: serde::Serializer>(unit: &DistanceUnit, to: S) -> Result<S::Ok, S::Error> {
    to.serialize_str(unit.as_str())
}

/// What the AI audit and a candidate's export hold of a [`Justification`]: the same members,
/// with no chip and no other recruiter text (spec §6.5).
#[derive(Serialize)]
pub struct AuditMatchJustification {
    semantic: Option<Semantic>,
    text: Option<AuditTextMatch>,
    matched_skills: Vec<AuditMatchedSkill>,
    experience_years: u32,
    distance: Option<ShownDistance>,
    preferences: AuditPreferences,
}

#[derive(Serialize, Deserialize)]
pub struct AuditTextMatch {
    pub rank: u32,
}

#[derive(Serialize)]
struct AuditMatchedSkill {
    skill: String,
    last_used: Option<String>,
}

#[derive(Serialize)]
struct AuditPreferences {
    pay: &'static str,
    contract_type: &'static str,
}

impl Justification {
    pub(super) fn stored(&self, unit: DistanceUnit) -> StoredJustification {
        let stated = |stated: bool| if stated { "match" } else { "not_stated" }.to_owned();
        StoredJustification {
            semantic: self.semantic,
            text: self.text_rank.map(|rank| AuditTextMatch { rank }),
            matched_skills: self
                .matched_skills
                .iter()
                .map(|matched| StoredMatchedSkill {
                    chip: matched.chip.clone(),
                    skill: matched.skill.clone(),
                    last_used: matched.last_used.clone(),
                })
                .collect(),
            experience_years: self.experience_years,
            distance: self.distance(unit).map(|shown| StoredDistance {
                value: shown.value,
                unit: shown.unit.as_str().to_owned(),
            }),
            preferences: Some(StoredPreferences {
                pay: stated(self.pay_stated),
                contract_type: stated(self.contract_type_stated),
            }),
        }
    }

    pub fn distance(&self, unit: DistanceUnit) -> Option<ShownDistance> {
        self.distance_km.map(|km| ShownDistance {
            value: (from_km(km, unit) * 10.0).round() / 10.0,
            unit,
        })
    }

    pub fn for_audit(&self, unit: DistanceUnit) -> AuditMatchJustification {
        let stated = |stated: bool| if stated { "match" } else { "not_stated" };
        AuditMatchJustification {
            semantic: self.semantic,
            text: self.text_rank.map(|rank| AuditTextMatch { rank }),
            matched_skills: self
                .matched_skills
                .iter()
                .map(|matched| AuditMatchedSkill {
                    skill: matched.skill.clone(),
                    last_used: matched.last_used.clone(),
                })
                .collect(),
            experience_years: self.experience_years,
            distance: self.distance(unit),
            preferences: AuditPreferences {
                pay: stated(self.pay_stated),
                contract_type: stated(self.contract_type_stated),
            },
        }
    }
}

/// Candidate PII, so it has no `Debug`.
#[derive(Clone)]
pub struct Hit {
    pub candidate_id: CandidateId,
    pub rank: u32,
    pub rrf: i64,
    pub contact: Contact,
    pub latest_position: Option<Position>,
    pub justification: Justification,
}

pub struct Page {
    pub semantic: SemanticUse,
    /// The guardrail's `warn` findings.
    pub warnings: Vec<Finding>,
    /// The words for sex or age the search did not rank by.
    pub protected: Vec<ProtectedTerm>,
    pub total: u32,
    pub hits: Vec<Hit>,
    pub next_cursor: Option<String>,
}

/// What a sealed cursor holds.
#[derive(Serialize, Deserialize)]
struct CursorKey {
    k1: i64,
    k2: i64,
    candidate: Uuid,
}

/// The natural-language searches one user may run in a minute.
pub const NATURAL_SEARCHES_PER_MINUTE: i32 = 20;

/// Counts one search of `actor` in the minute of `now`, or returns how long until it ends. The
/// lookup by identity key counts here too.
pub async fn take_search(
    pool: &PgPool,
    organization: OrganizationId,
    actor: Actor,
    now: Timestamp,
) -> Result<Result<(), Duration>, DbError> {
    let scope = b"talent.search.rate:";
    take_slot(pool, scope, SEARCHES_PER_MINUTE, organization, actor, now).await
}

/// [`take_search`] for the natural-language search, which spends the unit's LLM budget.
pub async fn take_natural_search(
    pool: &PgPool,
    organization: OrganizationId,
    actor: Actor,
    now: Timestamp,
) -> Result<Result<(), Duration>, DbError> {
    let scope = b"talent.natural_search.rate:";
    let limit = NATURAL_SEARCHES_PER_MINUTE;
    take_slot(pool, scope, limit, organization, actor, now).await
}

async fn take_slot(
    pool: &PgPool,
    scope: &[u8],
    limit: i32,
    organization: OrganizationId,
    actor: Actor,
    now: Timestamp,
) -> Result<Result<(), Duration>, DbError> {
    let mut hasher = Sha256::new();
    hasher.update(scope);
    hasher.update(organization.as_uuid().as_bytes());
    hasher.update(actor.kind().as_bytes());
    hasher.update(actor.to_json()["id"].to_string().as_bytes());
    let key: [u8; 32] = hasher.finalize().into();
    let start = window_start_of(now);
    if take_window(pool, &key, start, limit).await? {
        return Ok(Ok(()));
    }
    let end = clock::add(start, Duration::from_secs(60));
    Ok(Err(clock::until(now, end)))
}

fn window_start_of(now: Timestamp) -> Timestamp {
    let second = now.as_second();
    Timestamp::from_second(second - second.rem_euclid(60)).unwrap_or(now)
}

/// What runs a search.
#[derive(Clone)]
pub struct TalentSearch {
    pub pool: PgPool,
    pub embeddings: QueryEmbeddings,
    pub geocoder: Arc<dyn PostalGeocoder>,
    pub settings: SearchSettings,
    pub clock: Arc<dyn Clock>,
    pub lock_timeout: Duration,
}

/// What every attempt of one request shares.
struct Prepared<'a> {
    request: &'a PageRequest<'a>,
    kind: TalentSearchKind,
    screened: ScreenedQuery,
    centre: Option<(LatLon, f64)>,
    embedding: Option<QueryEmbedding>,
    canonical: String,
    associated: Vec<u8>,
    after: Option<SortKey>,
}

impl TalentSearch {
    pub async fn search(&self, request: PageRequest<'_>) -> Result<Page, SearchError> {
        let now = self.clock.now();
        take_search(&self.pool, request.organization_id, request.actor, now)
            .await?
            .map_err(SearchError::RateLimited)?;
        self.run(request, TalentSearchKind::Structured).await
    }

    /// The search after its caller took a rate slot: a natural-language search counts in a
    /// window of its own ([`take_natural_search`]).
    pub async fn run(
        &self,
        request: PageRequest<'_>,
        kind: TalentSearchKind,
    ) -> Result<Page, SearchError> {
        let now = self.clock.now();

        let chips: Vec<&str> = request.filter.skills.iter().map(String::as_str).collect();
        let screened =
            query::screen(request.semantic_text, &chips, request.country).map_err(|refusal| {
                match refusal {
                    Refusal::IdentityKey(keys) => SearchError::IdentityKey(keys),
                    Refusal::Blocked(findings) => SearchError::Blocked(findings),
                }
            })?;
        // The screening saw every chip, so its pointers keep the submitted index. From here on a
        // chip of only words for sex or age is not part of the search (spec §7.2).
        let mut filter = request.filter.clone();
        filter.skills.retain(|name| !only_protected_terms(name));
        let request = PageRequest {
            filter: &filter,
            ..request
        };
        if !screened.protected.is_empty()
            && screened.text_query.is_none()
            && request.filter.is_empty()
        {
            return Err(SearchError::OnlyProtectedTerms(screened.protected));
        }
        if screened.text_query.is_none() && request.filter.is_empty() {
            return Err(SearchError::EmptyQuery);
        }
        let centre = self.centre(request.filter)?;

        let canonical = json!({
            "semantic_text": request.semantic_text,
            "filter": request.filter,
        })
        .to_string();
        let mut associated = request.organization_id.as_uuid().as_bytes().to_vec();
        associated.extend_from_slice(request.business_unit_id.as_uuid().as_bytes());
        // The user, however they came: `/mcp` and either of their keys open the same cursor.
        associated.extend_from_slice(request.actor.kind().as_bytes());
        associated.extend_from_slice(request.actor.to_json()["id"].to_string().as_bytes());
        associated.extend_from_slice(&Sha256::digest(canonical.as_bytes()));
        let after = match request.cursor {
            None => None,
            Some(value) => Some(self.open(value, &associated)?),
        };

        let embedding = match &screened.embed_text {
            None => None,
            Some(text) => {
                self.embeddings
                    .embed(QueryRequest {
                        organization_id: request.organization_id,
                        business_unit_id: request.business_unit_id,
                        text,
                        request_id: request.request_id.clone(),
                        now,
                    })
                    .await?
            }
        };

        // One reservation per request, before any lock (ADR 0012 section 3).
        audit_budget::reserve(
            &self.pool,
            request.organization_id,
            request.limit,
            self.settings.audit_entries_per_minute,
            self.clock.now(),
        )
        .await?
        .map_err(|wait| {
            tracing::info!(
                metric = "talent_search_audit_budget_rejected_total",
                "a talent search was refused by its organization's audit budget"
            );
            SearchError::RateLimited(wait)
        })?;

        let prepared = Prepared {
            request: &request,
            kind,
            screened,
            centre,
            embedding,
            canonical,
            associated,
            after,
        };
        // At most one repair of a short indexed branch per request (ADR 0012 section 3).
        let mut exact_only = false;
        for _ in 0..ATTEMPTS {
            if let Some(page) = self.attempt(&prepared, &mut exact_only).await? {
                return Ok(page);
            }
        }
        Err(SearchError::Busy)
    }

    fn centre(&self, filter: &SearchFilter) -> Result<Option<(LatLon, f64)>, SearchError> {
        let Some(location) = &filter.location else {
            return Ok(None);
        };
        let Some((code, radius)) = location.postal_code.as_deref().zip(location.radius_km) else {
            return Ok(None);
        };
        CountryCode::parse(&location.country_code)
            .and_then(|country| self.geocoder.locate(country, code))
            .map(|centre| Some((centre, radius)))
            .ok_or(SearchError::PostalCodeUnknown)
    }

    fn open(&self, value: &str, associated: &[u8]) -> Result<SortKey, SearchError> {
        let plaintext = self
            .settings
            .sealer
            .open(value, associated)
            .ok_or(SearchError::Cursor)?;
        let key: CursorKey = serde_json::from_slice(&plaintext).map_err(|_| SearchError::Cursor)?;
        Ok(SortKey {
            k1: key.k1,
            k2: key.k2,
            candidate_id: CandidateId::from_uuid(key.candidate),
        })
    }

    fn seal(&self, key: SortKey, associated: &[u8]) -> Result<String, SearchError> {
        let plaintext = json!(CursorKey {
            k1: key.k1,
            k2: key.k2,
            candidate: key.candidate_id.as_uuid(),
        })
        .to_string();
        Ok(self
            .settings
            .sealer
            .seal(plaintext.as_bytes(), associated)?)
    }

    /// One guarded transaction. `None` when its guard dropped a row: it wrote nothing.
    async fn attempt(
        &self,
        prepared: &Prepared<'_>,
        exact_only: &mut bool,
    ) -> Result<Option<Page>, SearchError> {
        let request = prepared.request;
        let unit = request.business_unit_id;
        let filter = request.filter;
        let now = self.clock.now();
        let mut tx = TenantTx::begin_guarded(
            &self.pool,
            &TenantScope::new(request.organization_id),
            self.lock_timeout,
        )
        .await?;
        // A generic plan would not see how selective the filters are (ADR 0012 section 3).
        sqlx::query(
            "SELECT set_config('statement_timeout', $1, true),
                    set_config('plan_cache_mode', 'force_custom_plan', true)",
        )
        .bind(self.settings.statement_timeout.as_millis().to_string())
        .execute(tx.conn())
        .await?;
        let ranked = search::ranked(
            &mut tx,
            &SearchQuery {
                business_unit_id: unit,
                now,
                filters: Filters {
                    skill_keys: &prepared.screened.chip_keys,
                    min_years: filter.min_years,
                    max_years: filter.max_years,
                    // A radius replaces the country test (spec §6.3).
                    country_code: filter
                        .location
                        .as_ref()
                        .filter(|_| prepared.centre.is_none())
                        .map(|location| location.country_code.as_str()),
                    within: prepared.centre,
                    pay: filter.compensation.as_ref().map(|pay| PayCeiling {
                        max_cents: pay.max_cents,
                        currency: &pay.currency,
                        periods_per_year: pay.periods_per_year,
                    }),
                    contract_types: &filter.contract_types,
                    without_job: None,
                },
                text: prepared.screened.text_query.as_deref(),
                vector: prepared.embedding.as_ref().map(|e| QueryVector {
                    values: &e.values,
                    config_digest: &e.config_digest,
                }),
                after: prepared.after,
                // The lookahead row says whether a next page exists.
                rows: request.limit + 1,
                exact_only: *exact_only,
            },
        )
        .await?;
        *exact_only |= ranked.repaired;

        // Every selected candidate, the lookahead included.
        let Some(proofs) = guard(&mut tx, unit, &ranked.candidates, now).await? else {
            tracing::info!(
                metric = "talent_search_attempt_dropped_total",
                "a talent search page is computed again: a consent changed"
            );
            return Ok(None);
        };

        let shown = ranked.candidates.len().min(request.limit as usize);
        let described = Described {
            unit,
            chips: &filter.skills,
            centre: prepared.centre,
            fused: prepared.screened.text_query.is_some() || prepared.embedding.is_some(),
        };
        let Some(hits) = hits(&mut tx, &described, &ranked.candidates[..shown]).await? else {
            return Ok(None);
        };
        let next_cursor = match ranked.candidates.get(shown) {
            Some(_) => Some(self.seal(ranked.candidates[shown - 1].key, &prepared.associated)?),
            None => None,
        };

        record(&mut tx, prepared, ranked.total, &hits, &proofs, now).await?;
        tx.commit().await?;
        for (branch, rows) in [
            ("semantic", ranked.semantic_matches),
            ("text", ranked.text_matches),
        ] {
            tracing::info!(
                metric = "talent_search_branch_rows",
                branch,
                rows,
                "the size of a talent search branch"
            );
        }

        let semantic = match (&prepared.screened.embed_text, &prepared.embedding) {
            (None, _) => SemanticUse::NotRequested,
            (Some(_), None) => SemanticUse::Unavailable,
            (Some(_), Some(_)) => SemanticUse::Used,
        };
        Ok(Some(Page {
            semantic,
            warnings: prepared.screened.warnings.clone(),
            protected: prepared.screened.protected.clone(),
            total: ranked.total,
            hits,
            next_cursor,
        }))
    }
}

/// The proof of `ai_scoring` of every row, when both purposes of each are active under the
/// grants its profile was built with; `None` otherwise.
async fn guard(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    rows: &[RankedCandidate],
    now: Timestamp,
) -> Result<Option<HashMap<CandidateId, ConsentProof>>, SearchError> {
    let built: Vec<(CandidateId, [Uuid; 2])> = rows
        .iter()
        .map(|row| {
            let grants = [row.talent_pool_grant_id, row.ai_scoring_grant_id];
            (row.key.candidate_id, grants)
        })
        .collect();
    let in_pool = in_pool(tx, unit, &built, now).await?;
    Ok((in_pool.len() == built.len()).then_some(in_pool))
}

/// Which of the profiles are in the talent pool at `now`: both purposes active under the grants
/// the profile was built with (`[talent_pool, ai_scoring]`). It locks each candidate's row and
/// answers the proof of `ai_scoring` of those in it.
pub(super) async fn in_pool(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    profiles: &[(CandidateId, [Uuid; 2])],
    now: Timestamp,
) -> Result<HashMap<CandidateId, ConsentProof>, DbError> {
    let ids: Vec<CandidateId> = profiles.iter().map(|(candidate, _)| *candidate).collect();
    let purposes = [Purpose::TalentPool, Purpose::AiScoring];
    let mut active = require_active_consents_many(tx, unit, &ids, &purposes, now).await?;
    Ok(profiles
        .iter()
        .filter_map(|(candidate, grants)| {
            let proofs = active.remove(candidate)?;
            if !proofs.iter().map(|p| p.consent_id().as_uuid()).eq(*grants) {
                return None;
            }
            Some((*candidate, proofs.into_iter().next_back()?))
        })
        .collect())
}

/// What the description of a ranked result depends on besides its own rows.
pub(super) struct Described<'a> {
    pub unit: BusinessUnitId,
    /// The skills a result is matched against.
    pub chips: &'a [String],
    pub centre: Option<(LatLon, f64)>,
    /// Whether a branch ranked the result, so it has a fused score.
    pub fused: bool,
}

/// What the results show of their guarded candidates, read in two statements; `None` when a
/// profile is gone.
pub(super) async fn hits(
    tx: &mut TenantTx,
    described: &Described<'_>,
    rows: &[RankedCandidate],
) -> Result<Option<Vec<Hit>>, DbError> {
    let unit = described.unit;
    let organization = tx.organization_id().as_uuid();
    let ids: Vec<Uuid> = rows
        .iter()
        .map(|row| row.key.candidate_id.as_uuid())
        .collect();
    let mut candidates: HashMap<CandidateId, Candidate> =
        repo::candidates::get_many(tx, unit, &ids)
            .await?
            .into_iter()
            .map(|candidate| (candidate.id, candidate))
            .collect();
    let mut profiles = HashMap::with_capacity(ids.len());
    for row in sqlx::query(&tenant_sql(
        "SELECT p.candidate_id, r.parsed_profile_json, r.received_on::text AS received_on,
                p.latitude, p.longitude,
                c.desired_pay_min_cents IS NOT NULL AS pay_stated,
                cardinality(c.desired_contract_types) > 0 AS contract_type_stated
         FROM talent_profiles p
         JOIN candidates c ON c.organization_id = p.organization_id
             AND c.business_unit_id = p.business_unit_id AND c.id = p.candidate_id
         JOIN resume_parses r ON r.organization_id = p.organization_id
             AND r.business_unit_id = p.business_unit_id AND r.id = p.resume_parse_id
         WHERE /*tenant*/p.organization_id = $1 AND p.business_unit_id = $2
           AND p.candidate_id = ANY($3)",
    ))
    .bind(organization)
    .bind(unit.as_uuid())
    .bind(&ids)
    .fetch_all(tx.conn())
    .await?
    {
        profiles.insert(CandidateId::from_uuid(row.try_get("candidate_id")?), row);
    }
    let mut hits = Vec::with_capacity(rows.len());
    for row in rows {
        let id = row.key.candidate_id;
        let Some((candidate, stored)) = candidates.remove(&id).zip(profiles.get(&id)) else {
            return Ok(None);
        };
        hits.push(hit(described, row, candidate, stored)?);
    }
    Ok(Some(hits))
}

fn hit(
    described: &Described<'_>,
    row: &RankedCandidate,
    candidate: Candidate,
    stored: &PgRow,
) -> Result<Hit, DbError> {
    let candidate_id = row.key.candidate_id;
    let parsed: Option<Value> = stored.try_get("parsed_profile_json")?;
    let parsed: Option<ParsedProfile> = parsed.and_then(|v| serde_json::from_value(v).ok());
    let received: Option<String> = stored.try_get("received_on")?;
    let received = received
        .as_deref()
        .and_then(|date| date.get(..7))
        .and_then(Month::parse);
    let point = stored
        .try_get::<Option<f64>, _>("latitude")?
        .zip(stored.try_get::<Option<f64>, _>("longitude")?)
        .map(|(latitude, longitude)| LatLon {
            latitude,
            longitude,
        });

    let matched_skills = match (&parsed, received) {
        (Some(profile), Some(received)) => matched_skills(described.chips, profile, received),
        _ => Vec::new(),
    };
    let experience = match (&parsed, received) {
        (Some(profile), Some(received)) => experience_months(profile, received) / 12,
        _ => 0,
    };
    Ok(Hit {
        candidate_id,
        rank: row.rank,
        rrf: if described.fused { row.key.k1 } else { 0 },
        latest_position: parsed.as_ref().and_then(latest_position),
        justification: Justification {
            semantic: row.semantic.as_ref().map(|found| Semantic {
                rank: found.rank,
                similarity: per_mille(1.0 - found.distance),
            }),
            text_rank: row.text_rank,
            matched_skills,
            experience_years: u32::try_from(row.experience_months / 12).unwrap_or(experience),
            distance_km: described
                .centre
                .zip(point)
                .map(|((centre, _), point)| distance(centre, point, DistanceUnit::Km)),
            pay_stated: stored.try_get("pay_stated")?,
            contract_type_stated: stored.try_get("contract_type_stated")?,
        },
        contact: Contact::of(&candidate),
    })
}

fn per_mille(cosine: f64) -> u32 {
    // The clamp makes the conversion exact.
    (cosine * 1000.0).round().clamp(0.0, 1000.0) as u32
}

/// The current position, else the one that ended last.
fn latest_position(profile: &ParsedProfile) -> Option<Position> {
    profile
        .positions
        .iter()
        .max_by_key(|p| {
            (
                p.end.is_none(),
                p.end.as_deref().and_then(Month::parse),
                Month::parse(&p.start),
            )
        })
        .map(|p| Position {
            title: p.title.clone(),
            start: p.start.clone(),
            end: p.end.clone(),
        })
}

fn matched_skills(chips: &[String], profile: &ParsedProfile, received: Month) -> Vec<MatchedSkill> {
    chips
        .iter()
        .filter_map(|chip| {
            let asked = chip_keys(chip);
            if asked.is_empty() {
                return None;
            }
            let skill = profile.skills.iter().find(|skill| {
                let held = skill_keys_of(&skill.name);
                asked.iter().all(|key| held.contains(key))
            })?;
            Some(MatchedSkill {
                chip: chip.clone(),
                skill: skill.name.clone(),
                last_used: last_used(skill, received).map(|month| month.to_string()),
            })
        })
        .collect()
}

/// What the AI audit keeps of one result.
fn audit_outcome(hit: &Hit, unit: DistanceUnit, embedding: Option<&QueryEmbedding>) -> Value {
    let mut outcome = json!({
        "rank": hit.rank,
        "rrf": hit.rrf,
        "justification": hit.justification.for_audit(unit),
    });
    if let Some(embedding) = embedding {
        outcome["query_embedding"] = json!({
            "provider": embedding.provider.as_str(),
            "model": embedding.model,
            "input_tokens": embedding.input_tokens,
        });
    }
    outcome
}

/// The page's AI audit rows, the chain head taken last, and its `talent_pool.searched` row.
async fn record(
    tx: &mut TenantTx,
    prepared: &Prepared<'_>,
    total: u32,
    hits: &[Hit],
    proofs: &HashMap<CandidateId, ConsentProof>,
    now: Timestamp,
) -> Result<(), SearchError> {
    let request = prepared.request;
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(request.business_unit_id),
            actor: request.actor,
            subject: Subject::BusinessUnit(request.business_unit_id),
            event: AuditEvent::TalentPoolSearched {
                kind: prepared.kind,
                total,
                candidate_ids: hits.iter().map(|hit| hit.candidate_id).collect(),
            },
            trace_id: request.trace_id.clone(),
            occurred_at: now,
        },
    )
    .await?;

    let weights = Weights {
        talent_search: Some(TalentSearchWeights {
            kind: Some(prepared.kind),
            rrf_k: u32::try_from(RRF_K).ok(),
            filter: None,
        }),
        ..Weights::default()
    };
    let outcomes: Vec<Value> = hits
        .iter()
        .map(|hit| audit_outcome(hit, request.distance_unit, prepared.embedding.as_ref()))
        .collect();
    let inputs = [("search", prepared.canonical.as_str())];
    let entries: Vec<(&ConsentProof, ComputedEntry<'_>)> = hits
        .iter()
        .zip(&outcomes)
        .filter_map(|(hit, outcome)| {
            let entry = ComputedEntry {
                feature: "talent.search",
                llm_purpose: "talent.rank",
                embedding: prepared
                    .embedding
                    .as_ref()
                    .map(|e| (e.provider, e.model.as_str())),
                prompt_version: "talent-v1",
                weights: &weights,
                inputs: &inputs,
                outcome,
            };
            proofs.get(&hit.candidate_id).map(|proof| (proof, entry))
        })
        .collect();
    ai_audit::append_computed_many(tx, &entries, now).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A job criterion, unlike a search chip, is often a whole phrase.
    #[test]
    fn a_criterion_of_five_words_names_the_one_skill_that_holds_it() {
        let profile: ParsedProfile = serde_json::from_value(json!({
            "version": 1,
            "positions": [],
            "skills": [
                { "name": "SQL e modelagem de processos" },
                { "name": "SQL e modelagem de dados" },
            ],
            "languages": [],
        }))
        .expect("a profile");
        let received = Month::parse("2026-01").expect("a month");

        let matched = matched_skills(&["SQL e modelagem de dados".to_owned()], &profile, received);

        let skills: Vec<&str> = matched.iter().map(|m| m.skill.as_str()).collect();
        assert_eq!(skills, ["SQL e modelagem de dados"]);
    }
}
