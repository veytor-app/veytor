//! `GET /v1/portal/applications` (resume matching spec §7.10): the candidate's applications and,
//! in an email link session, the explanation of each in plain language. Never a score, a tier, a
//! weight or a rank.

use std::collections::{HashMap, HashSet};

use jiff::Timestamp;
use sqlx::Row;
use uuid::Uuid;

use crate::ai::EmbeddingSupport;
use crate::db::DbError;
use crate::fit::{
    self, Citation, ExplanationDimension, ExplanationEvidence, ExplanationItem,
    ExplanationPolarity, ExplanationStatus,
};
use crate::jobs::{Criterion, Requirements};
use crate::portal::PortalPrincipal;
use crate::portal::overview::PortalContext;
use crate::portal::projection::{ReadGrade, project};
use crate::privacy::registry::{CandidateRef, CurrentKeys};
use crate::privacy::requests::{RequestKind, RequestStatus};
use crate::repo::{self, from_micros, privacy_requests, tenant_sql};
use crate::resumes::privacy::{previous_address_explanations, withheld_requests};
use crate::tenancy::TenantTx;

/// An application of a job that was never approved has no title a candidate may read, and is
/// left out.
const APPLICATIONS: &str = "\
SELECT a.id, j.approved_title, j.candidate_explanation_visible,
    j.requirements_json::text AS requirements,
    (extract(epoch FROM a.created_at) * 1000000)::bigint AS created_at
FROM applications a
JOIN jobs j
  ON j.organization_id = a.organization_id AND j.business_unit_id = a.business_unit_id
  AND j.id = a.job_id
WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.candidate_id = $3
  AND j.approved_title IS NOT NULL
ORDER BY a.created_at DESC, a.id DESC";

const CONSENTED: &str = "\
SELECT EXISTS (SELECT 1 FROM privacy_consents
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
      AND purpose = 'ai_scoring' AND action = 'granted'
      AND talvoro_consent_active(organization_id, business_unit_id, candidate_id, purpose, id,
            to_timestamp($4::float8 / 1000000)))";

/// One criterion in plain language. Candidate PII, so it has no `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct PortalCriterion {
    pub name: String,
    pub dimension: ExplanationDimension,
    pub polarity: ExplanationPolarity,
    pub statement: String,
    /// The resume's own words, only when the quote was verified or relocated.
    pub quote: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct PortalEvaluation {
    pub ai_audit_entry_id: Uuid,
    pub evaluated_at: Timestamp,
    pub criteria: Vec<PortalCriterion>,
    /// The candidate's latest human review request on this entry.
    pub human_review: Option<(Uuid, RequestStatus)>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct PortalApplication {
    pub id: Uuid,
    pub job_title: String,
    pub business_unit_name: String,
    pub created_at: Timestamp,
    pub evaluation: Option<PortalEvaluation>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct PortalApplications {
    pub items: Vec<PortalApplication>,
    /// Evaluations left out because their document came under a previous address.
    pub withheld: u64,
}

/// The applications of the principal's candidate, newest first, as the session's proof grade
/// reads them. `None` when the candidate is gone or anonymized.
pub async fn applications(
    tx: &mut TenantTx,
    principal: &PortalPrincipal,
    support: &EmbeddingSupport,
    now: Timestamp,
) -> Result<Option<PortalApplications>, DbError> {
    let Some(context) = PortalContext::load(tx, principal, false).await? else {
        return Ok(None);
    };
    let Some(fields) = context.candidate.fields() else {
        return Ok(None);
    };
    let unit = principal.business_unit_id;
    let candidate = principal.candidate_id;
    let grade = match principal.proof.phone_issue_seq() {
        None => ReadGrade::EmailLink,
        Some(issue_seq) => {
            let standing =
                repo::phone_state::standing(tx, unit, candidate, issue_seq, now, false).await?;
            if standing.enrolled {
                ReadGrade::EnrolledPhone
            } else {
                ReadGrade::UnenrolledPhone
            }
        }
    };
    let organization = tx.organization_id();
    // A phone session reads no evaluation, so nothing about one is read or counted for it.
    let link = grade == ReadGrade::EmailLink;
    let consented: bool = link
        && sqlx::query_scalar(&tenant_sql(CONSENTED))
            .bind(organization.as_uuid())
            .bind(unit.as_uuid())
            .bind(candidate.as_uuid())
            .bind(now.as_microsecond() as f64)
            .fetch_one(tx.conn())
            .await?;
    let mut previous = HashSet::new();
    let mut reviews = Vec::new();
    if consented {
        let current = CurrentKeys::of(
            principal.keys(),
            organization,
            fields.email.as_deref(),
            fields.phone.as_deref(),
        );
        previous = previous_address_explanations(tx, unit, candidate, &current, now).await?;
        reviews = privacy_requests::list(
            tx,
            privacy_requests::Filter {
                unit: Some(unit),
                candidate: Some(candidate),
                kind: Some(RequestKind::HumanReview),
                ..Default::default()
            },
            now,
        )
        .await?;
        // Dropped before the latest one is picked, so an older readable request still shows.
        let reference = CandidateRef {
            business_unit_id: unit,
            candidate_id: candidate,
            at: now,
        };
        let hidden = withheld_requests(tx, &reference, &current).await?;
        reviews.retain(|request| !hidden.contains(&request.id));
    }
    let rows = sqlx::query(&tenant_sql(APPLICATIONS))
        .bind(organization.as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    // Only the applications that may show an explanation are asked for, and only with consent.
    let mut visible: Vec<Uuid> = Vec::new();
    if consented {
        for row in &rows {
            if row.try_get("candidate_explanation_visible")? {
                visible.push(row.try_get("id")?);
            }
        }
    }
    let mut explanations = HashMap::new();
    if !visible.is_empty() {
        let inputs =
            fit::current_explanation_inputs(tx, principal.keys(), support, unit, &visible).await?;
        let wanted: Vec<_> = inputs
            .into_iter()
            .map(|(application, input)| (application, input.input_hash))
            .collect();
        explanations = fit::current_explanations(tx, unit, &wanted, now).await?;
    }
    let mut items = Vec::new();
    let mut withheld = 0;
    for row in &rows {
        let id: Uuid = row.try_get("id")?;
        let mut evaluation = None;
        if consented && row.try_get("candidate_explanation_visible")? {
            let explanation = explanations.remove(&id);
            let shown = explanation.and_then(|explanation| {
                (explanation.status == ExplanationStatus::Succeeded)
                    .then_some(())
                    .and(explanation.ai_audit_entry_id)
                    .zip(explanation.completed_at)
                    .map(|(entry, at)| (entry, at, explanation.items))
            });
            match shown {
                Some((entry, evaluated_at, stored)) => {
                    let requirements: Requirements =
                        serde_json::from_str(row.try_get("requirements")?).map_err(|_| {
                            DbError::Query("a stored job column does not parse".into())
                        })?;
                    evaluation = Some(PortalEvaluation {
                        ai_audit_entry_id: entry,
                        evaluated_at,
                        criteria: criteria(&requirements.criteria, stored),
                        human_review: reviews
                            .iter()
                            .filter(|request| {
                                request
                                    .ai_audit_entry_id
                                    .is_some_and(|id| id.as_uuid() == entry)
                            })
                            .max_by_key(|request| (request.created_at, request.id))
                            .map(|request| (request.id, request.status)),
                    });
                }
                None => withheld += u64::from(previous.contains(&id)),
            }
        }
        let row = PortalApplication {
            id,
            job_title: row.try_get("approved_title")?,
            business_unit_name: context.unit.name.clone(),
            created_at: from_micros(row.try_get("created_at")?),
            evaluation,
        };
        items.extend(project(grade, row));
    }
    Ok(Some(PortalApplications { items, withheld }))
}

fn criteria(job: &[Criterion], items: Vec<ExplanationItem>) -> Vec<PortalCriterion> {
    items
        .into_iter()
        .filter_map(|item| {
            let name = job.iter().find(|c| c.id == item.criterion_id)?.name.clone();
            let found = matches!(
                item.evidence,
                ExplanationEvidence::Verified | ExplanationEvidence::Relocated
            );
            let quote = match item.citation {
                Some(Citation::Resume { quote, .. } | Citation::Transcript { quote, .. })
                    if found =>
                {
                    Some(quote)
                }
                _ => None,
            };
            Some(PortalCriterion {
                name,
                dimension: item.dimension,
                polarity: item.polarity,
                statement: item.statement,
                quote,
            })
        })
        .collect()
}
