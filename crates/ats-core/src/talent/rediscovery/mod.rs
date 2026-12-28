//! Automatic talent rediscovery (talent pool search spec §§6.6 and 6.7; ADR 0012 section 6):
//! a job that opens suggests people from its unit's talent pool. This module derives the job's
//! query and records the run in the transaction that opens the job; `run` executes it.

mod run;
mod staff;

pub use staff::{
    Add, AddPlan, ListedRun, ListedSuggestion, PlanAutomation, PlanOutcome, Rediscovery,
    StaffError, add, add_plan, dismiss, list,
};

pub use run::renew_lease;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

use crate::country_packs::{CountryCode, DistanceUnit};
use crate::db::DbError;
use crate::fit::score::criteria_digest;
use crate::geo::from_km;
use crate::ids::{BusinessUnitId, JobId, TalentRediscoveryRunId};
use crate::jobs::{SalaryPeriod, WorkplaceType};
use crate::privacy::ai_audit::canonical_inputs;
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::repo::jobs::Job;
use crate::repo::{self, tenant_sql};
use crate::tenancy::TenantTx;

use super::identity_runs::identity_runs;
use super::query::reduced;
use super::queue::{self, REDISCOVERY_QUEUE, RediscoveryInput};

/// The most candidates a run suggests.
pub const REDISCOVERY_LIMIT: u32 = 20;

/// `talent_rediscovery_runs.trigger`: the transition to `open` a run belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    JobOpened,
    JobReopened,
}

impl Trigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::JobOpened => "job_opened",
            Self::JobReopened => "job_reopened",
        }
    }
}

/// The `StructuredSearchFilter` a run derives from its job, in the shape it is stored and
/// audited in. It is job data and holds no skill chip: criteria rank, they do not exclude.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunFilter {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub experience: Option<RunExperience>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<RunLocation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compensation: Option<RunCompensation>,
    pub contract_types: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunExperience {
    pub min_years: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunLocation {
    pub country_code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub postal_code: Option<String>,
    /// In the unit's distance unit; only with a postal code.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub radius: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunCompensation {
    pub max_cents: i64,
    pub currency: String,
    pub period: String,
}

fn periods_per_year(period: &str) -> Option<i64> {
    Some(match SalaryPeriod::parse(period)? {
        SalaryPeriod::Year => 1,
        SalaryPeriod::Month => 12,
        SalaryPeriod::Week => 52,
        SalaryPeriod::Day => 260,
        SalaryPeriod::Hour => 2080,
    })
}

/// The radius of a run around an on-site or hybrid job: 50 km, or 30 mi.
fn radius(unit: DistanceUnit) -> u32 {
    match unit {
        DistanceUnit::Km => 50,
        DistanceUnit::Mi => 30,
    }
}

/// What a run searches for, derived from its job alone (spec §6.6 step 2).
struct JobQuery {
    /// The title and each criterion's name, one per line; what is embedded.
    semantic_text: String,
    /// The criterion names, for the full-text branch.
    text_query: String,
    /// The criterion names as the job holds them, which results are matched against.
    criteria: Vec<String>,
    filter: RunFilter,
    criteria_digest: [u8; 32],
    distance_unit: DistanceUnit,
}

impl JobQuery {
    /// SHA-256 of the canonical encoding of the query.
    fn digest(&self) -> [u8; 32] {
        let filter = serde_json::to_string(&self.filter).expect("a run filter serializes");
        let mut hasher = Sha256::new();
        hasher.update(b"talvoro.rediscovery-query.v1");
        hasher.update(canonical_inputs([
            ("semantic_text", self.semantic_text.as_str()),
            ("text_query", self.text_query.as_str()),
            ("filter", filter.as_str()),
        ]));
        hasher.finalize().into()
    }
}

/// Job text under the rules a search applies to a recruiter's: no identity run and no number run
/// reaches the provider, the cache digest or the full-text query. A search refuses an identity
/// run; a run has nobody to refuse, so it removes it.
fn cleaned(text: &str, country: CountryCode) -> String {
    let runs = identity_runs(text, country);
    let mut offset = 0;
    let kept: String = text
        .chars()
        .filter(|c| {
            let at = offset;
            offset += u32::try_from(c.len_utf16()).unwrap_or_default();
            !runs.iter().any(|run| (run.start..run.end).contains(&at))
        })
        .collect();
    reduced(&kept)
}

/// The query of `job` as this transaction reads it.
async fn job_query(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: &Job,
) -> Result<JobQuery, DbError> {
    let business_unit = repo::business_units::get(tx, unit)
        .await?
        .ok_or_else(|| DbError::Query("a job has no business unit".into()))?;
    let country = CountryCode::parse(&business_unit.country_code)
        .ok_or_else(|| DbError::Query("a stored country does not parse".into()))?;
    let seniority = crate::fit::read::jobs(tx, unit, &[job.id.as_uuid()])
        .await?
        .remove(&job.id.as_uuid())
        .and_then(|facts| facts.settings.seniority_level);
    let content = &job.content;
    let criteria: Vec<String> = content
        .requirements
        .criteria
        .iter()
        .map(|criterion| criterion.name.clone())
        .collect();
    let lines = |texts: &[&str]| -> Vec<String> {
        texts
            .iter()
            .map(|text| cleaned(text, country))
            .filter(|line| !line.is_empty())
            .collect()
    };
    let mut texts = vec![content.title.as_str()];
    texts.extend(criteria.iter().map(String::as_str));
    let semantic_text = lines(&texts).join("\n");
    let text_query = lines(&texts[1..]).join(" ");

    let near = content
        .location
        .postal_code
        .clone()
        .filter(|_| content.workplace_type != WorkplaceType::Remote);
    let filter = RunFilter {
        experience: seniority.map(|level| RunExperience {
            min_years: level.min_years(),
        }),
        location: Some(RunLocation {
            country_code: content.location.country.as_str().to_owned(),
            radius: near.as_ref().map(|_| radius(business_unit.distance_unit)),
            postal_code: near,
        }),
        compensation: content.salary.map(|salary| RunCompensation {
            max_cents: salary.max_minor_units,
            currency: content.currency.as_str().to_owned(),
            period: salary.period.as_str().to_owned(),
        }),
        contract_types: content.contract_type.clone().into_iter().collect(),
    };
    Ok(JobQuery {
        semantic_text,
        text_query,
        criteria,
        filter,
        criteria_digest: criteria_digest(&content.requirements.criteria),
        distance_unit: business_unit.distance_unit,
    })
}

/// The radius of a filter in kilometres.
fn radius_km(radius: u32, unit: DistanceUnit) -> f64 {
    f64::from(radius) / from_km(1.0, unit)
}

/// Writes the `talent_rediscovery.completed` row of a run that reached a final status.
async fn audit_completed(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    run_id: TalentRediscoveryRunId,
    status: &'static str,
    semantic: Option<&'static str>,
    now: jiff::Timestamp,
) -> Result<(), DbError> {
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor: Actor::System,
            subject: Subject::Job(job),
            event: AuditEvent::TalentRediscoveryCompleted {
                run_id,
                status,
                semantic,
            },
            trace_id: None,
            occurred_at: now,
        },
    )
    .await?;
    Ok(())
}

/// Records the run of a transition to `open`, in that transition's transaction, which holds the
/// job `FOR UPDATE`. A run still pending from an earlier transition is reused when the job's
/// criteria and query are the ones it was made for, and otherwise ends `skipped`.
pub(crate) async fn on_job_opened(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    trigger: Trigger,
    opened_at: jiff::Timestamp,
) -> Result<(), DbError> {
    let organization = tx.organization_id().as_uuid();
    let row = repo::jobs::get(tx, unit, job)
        .await?
        .ok_or_else(|| DbError::Query("an opened job is gone".into()))?;
    let query = job_query(tx, unit, &row).await?;
    let (criteria, digest) = (query.criteria_digest, query.digest());

    let pending: Option<(Uuid, Vec<u8>, Vec<u8>)> = sqlx::query_as(&tenant_sql(
        "SELECT id, criteria_digest, query_digest FROM talent_rediscovery_runs
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
           AND status = 'pending'
         FOR UPDATE",
    ))
    .bind(organization)
    .bind(unit.as_uuid())
    .bind(job.as_uuid())
    .fetch_optional(tx.conn())
    .await?;
    let run_id = match pending {
        Some((id, stored_criteria, stored_query))
            if stored_criteria == criteria && stored_query == digest =>
        {
            id
        }
        other => {
            if let Some((id, ..)) = other {
                sqlx::query(&tenant_sql(
                    "UPDATE talent_rediscovery_runs
                     SET status = 'skipped', failure_code = 'job_changed',
                         completed_at = $3::text::timestamptz
                     WHERE /*tenant*/organization_id = $1 AND id = $2",
                ))
                .bind(organization)
                .bind(id)
                .bind(opened_at.to_string())
                .execute(tx.conn())
                .await?;
                let run = TalentRediscoveryRunId::from_uuid(id);
                audit_completed(tx, unit, job, run, "skipped", None, opened_at).await?;
            }
            let id = TalentRediscoveryRunId::new().as_uuid();
            sqlx::query(
                "INSERT INTO talent_rediscovery_runs (id, organization_id, business_unit_id,
                     job_id, trigger, opened_at, criteria_digest, query_digest, created_at)
                 VALUES ($1, $2, $3, $4, $5, $6::text::timestamptz, $7, $8,
                     $6::text::timestamptz)",
            )
            .bind(id)
            .bind(organization)
            .bind(unit.as_uuid())
            .bind(job.as_uuid())
            .bind(trigger.as_str())
            .bind(opened_at.to_string())
            .bind(&criteria[..])
            .bind(&digest[..])
            .execute(tx.conn())
            .await?;
            id
        }
    };
    let input = RediscoveryInput {
        organization_id: organization,
        run_id,
    };
    queue::enqueue(
        tx.conn(),
        REDISCOVERY_QUEUE,
        &input,
        std::time::Duration::ZERO,
    )
    .await
}
