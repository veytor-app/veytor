//! What the mapping check and the planner read from the unit (migration importer spec §§6.2 and
//! 6.4). The mapping request, the dry run and the commit load it with the same function.

use std::collections::BTreeSet;

use jiff::Timestamp;

use super::model::Mapping;
use super::{JobTarget, PlanRules, StageTarget};
use crate::candidates::identity::Digest;
use crate::country_packs::CountryCode;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, JobId, PipelineStageId};
use crate::jobs::JobStatus;
use crate::repo::{business_units, jobs, pipeline};
use crate::tenancy::TenantTx;

/// The unit's settings and the jobs a mapping names.
#[derive(Debug, Clone)]
pub struct UnitRules {
    pub country: CountryCode,
    pub retention_days: Option<u32>,
    /// Whether the organization has a channel that sends codes to phones.
    pub code_channel: bool,
    /// The jobs of the unit that the mapping names, each with every stage, archived ones too.
    pub jobs: Vec<JobTarget>,
}

impl UnitRules {
    /// The planner's rules for `mapping` at `now`.
    pub fn plan_rules<'a>(
        &'a self,
        mapping: &'a Mapping,
        now: Timestamp,
        tax_id_digest: &'a (dyn Fn(&str, &str) -> Digest + Send + Sync),
    ) -> PlanRules<'a> {
        PlanRules {
            mapping,
            unit_country: self.country,
            unit_retention_days: self.retention_days,
            now,
            jobs: &self.jobs,
            code_channel: self.code_channel,
            tax_id_digest,
        }
    }
}

/// `None` when the unit does not exist.
pub async fn load_unit_rules(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    mapping: &Mapping,
    code_channel: bool,
) -> Result<Option<UnitRules>, DbError> {
    let Some(stored) = business_units::get(tx, unit).await? else {
        return Ok(None);
    };
    let country = CountryCode::parse(&stored.country_code)
        .ok_or_else(|| DbError::Query("a business unit holds an unknown country".into()))?;
    let named: BTreeSet<JobId> = mapping
        .values
        .job
        .values()
        .flatten()
        .chain(mapping.values.stage.keys())
        .copied()
        .collect();
    let ids: Vec<_> = named.into_iter().map(JobId::as_uuid).collect();
    let mut found = Vec::new();
    for job in jobs::get_many(tx, unit, &ids).await? {
        let stages = pipeline::list_stages(tx, unit, job.id, true)
            .await?
            .into_iter()
            .map(|stage| StageTarget {
                id: PipelineStageId::from_uuid(stage.id),
                active: stage.category == "active",
                archived: stage.archived_at.is_some(),
            })
            .collect();
        found.push(JobTarget {
            id: job.id,
            open: job.status == JobStatus::Open,
            stages,
        });
    }
    Ok(Some(UnitRules {
        country,
        retention_days: stored.retention_days,
        code_channel,
        jobs: found,
    }))
}
