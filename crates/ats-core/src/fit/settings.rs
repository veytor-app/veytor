//! The rules of a job's match settings and their save (resume matching spec §§6.6, 7.5).

use uuid::Uuid;

use super::MatchSettings;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, JobId};
use crate::repo::tenant_sql;
use crate::tenancy::TenantTx;

/// Why settings, or preview weights, are refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsIssue {
    /// A weight is above 100, or the three do not sum to 100.
    Weights,
    RecencyWindow,
    /// No component with a weight above 0 is used.
    NoActiveComponent,
}

impl SettingsIssue {
    #[must_use]
    pub fn pointer(self) -> &'static str {
        match self {
            Self::Weights | Self::NoActiveComponent => "/weights",
            Self::RecencyWindow => "/recency_window_months",
        }
    }

    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::Weights => "match_settings.weights_sum",
            Self::RecencyWindow => "match_settings.recency_window",
            Self::NoActiveComponent => "match_settings.no_active_component",
        }
    }
}

impl MatchSettings {
    /// # Errors
    ///
    /// The first rule of §6.6 the settings break.
    pub fn validate(&self) -> Result<(), SettingsIssue> {
        let w = self.weights;
        let sum = u16::from(w.overall_skill) + u16::from(w.recent_skill) + u16::from(w.seniority);
        if sum != 100 {
            return Err(SettingsIssue::Weights);
        }
        if !(12..=60).contains(&self.recency_window_months) {
            return Err(SettingsIssue::RecencyWindow);
        }
        let seniority_used = self.seniority_level.is_some() && w.seniority > 0;
        if w.overall_skill == 0 && w.recent_skill == 0 && !seniority_used {
            return Err(SettingsIssue::NoActiveComponent);
        }
        Ok(())
    }
}

/// Stores `settings` as the next version and returns it. The caller holds the job row and has validated them.
pub async fn save(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    settings: &MatchSettings,
) -> Result<i32, DbError> {
    let json = serde_json::to_string(settings)
        .map_err(|_| DbError::Query("match settings do not serialize".into()))?;
    let version: Option<i32> = sqlx::query_scalar(&tenant_sql(
        "UPDATE jobs SET match_settings = $4::jsonb,
             match_settings_version = match_settings_version + 1
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
         RETURNING match_settings_version",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(unit.as_uuid())
    .bind(job.as_uuid())
    .bind(json)
    .fetch_optional(tx.conn())
    .await?;
    version.ok_or_else(|| DbError::Query("the locked job is gone".into()))
}

/// Whether the job's candidates see their evaluation, or `None` when the unit holds no such job.
pub async fn candidate_visible(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
) -> Result<Option<bool>, DbError> {
    Ok(sqlx::query_scalar(&tenant_sql(
        "SELECT candidate_explanation_visible FROM jobs
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(unit.as_uuid())
    .bind(job.as_uuid())
    .fetch_optional(tx.conn())
    .await?)
}

/// Stores who sees the evaluation. It is no scoring setting, so the settings version stays.
/// The caller holds the job row.
pub async fn set_candidate_visible(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    visible: bool,
) -> Result<(), DbError> {
    let updated: Option<Uuid> = sqlx::query_scalar(&tenant_sql(
        "UPDATE jobs SET candidate_explanation_visible = $4
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
         RETURNING id",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(unit.as_uuid())
    .bind(job.as_uuid())
    .bind(visible)
    .fetch_optional(tx.conn())
    .await?;
    updated
        .map(|_| ())
        .ok_or_else(|| DbError::Query("the locked job is gone".into()))
}

/// Whether the job's candidates see their evaluation, or `None` when the unit holds no such job.
pub async fn candidate_visible(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
) -> Result<Option<bool>, DbError> {
    Ok(sqlx::query_scalar(&tenant_sql(
        "SELECT candidate_explanation_visible FROM jobs
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(unit.as_uuid())
    .bind(job.as_uuid())
    .fetch_optional(tx.conn())
    .await?)
}

/// Stores who sees the evaluation. It is no scoring setting, so the settings version stays.
/// The caller holds the job row.
pub async fn set_candidate_visible(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    visible: bool,
) -> Result<(), DbError> {
    let updated: Option<Uuid> = sqlx::query_scalar(&tenant_sql(
        "UPDATE jobs SET candidate_explanation_visible = $4
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
         RETURNING id",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(unit.as_uuid())
    .bind(job.as_uuid())
    .bind(visible)
    .fetch_optional(tx.conn())
    .await?;
    updated
        .map(|_| ())
        .ok_or_else(|| DbError::Query("the locked job is gone".into()))
}

/// The stored settings of the job, or `None` when the unit holds no such job.
pub async fn stored(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
) -> Result<Option<MatchSettings>, DbError> {
    Ok(super::read::jobs(tx, unit, &[job.as_uuid()])
        .await?
        .remove(&job.as_uuid())
        .map(|facts| facts.settings))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fit::{MatchWeights, SeniorityLevel};

    fn settings(o: u8, r: u8, s: u8, level: Option<SeniorityLevel>) -> MatchSettings {
        MatchSettings {
            weights: MatchWeights {
                overall_skill: o,
                recent_skill: r,
                seniority: s,
            },
            recency_window_months: 36,
            seniority_level: level,
        }
    }

    #[test]
    fn each_rule_refuses() {
        assert_eq!(MatchSettings::default().validate(), Ok(()));
        for (o, r, s) in [(40, 40, 19), (101, 0, 0), (200, 200, 212)] {
            let issue = settings(o, r, s, None).validate();
            assert_eq!(issue, Err(SettingsIssue::Weights));
        }
        assert_eq!(
            settings(0, 0, 100, None).validate(),
            Err(SettingsIssue::NoActiveComponent)
        );
        assert_eq!(
            settings(0, 0, 100, Some(SeniorityLevel::Mid)).validate(),
            Ok(())
        );
        for (months, valid) in [(11, false), (12, true), (60, true), (61, false)] {
            let window = MatchSettings {
                recency_window_months: months,
                ..MatchSettings::default()
            };
            assert_eq!(window.validate().is_ok(), valid, "{months}");
        }
    }
}
