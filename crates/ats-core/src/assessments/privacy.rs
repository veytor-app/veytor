//! Candidate corrections, exports and erasure share the candidate lock.

use serde::Serialize;
use sqlx::types::Json;
use utoipa::ToSchema;
use uuid::Uuid;

use super::{disc::DiscVector, runner::recipient_digest, scoring::Answers, templates::Content};

use crate::db::DbError;
use crate::ids::{AssessmentSubmissionId, BusinessUnitId, CandidateId};
use crate::privacy::ExportAudience;
use crate::privacy::audit::{Actor, AssessmentAction, AuditEvent, NewAuditEntry, Subject};
use crate::privacy::registry::{
    CandidateDataProvider, CandidateRef, CurrentKeys, ExportSection, PrivacyError,
};
use crate::repo::tenant_sql;
use crate::storage::{BoxFuture, ObjectKey};
use crate::tenancy::TenantTx;

pub(crate) struct Assessments;
pub(crate) static PROVIDER: Assessments = Assessments;

#[derive(sqlx::FromRow)]
struct ExportRow {
    id: Uuid,
    job_id: Uuid,
    kind: String,
    template_snapshot: Json<Content>,
    status: String,
    invited_at: i64,
    expires_at: i64,
    started_at: Option<i64>,
    deadline_at: Option<i64>,
    finalized_at: Option<i64>,
    answers: Json<Answers>,
    earned_points: Option<i32>,
    total_points: Option<i32>,
    passed: Option<bool>,
    knockout_flagged: Option<bool>,
    progression: Option<String>,
    disc: Option<Json<DiscVector>>,
}

#[derive(Serialize, ToSchema)]
pub struct ExportQuestion {
    id: String,
    prompt: String,
    options: Vec<ExportOption>,
}

#[derive(Serialize, ToSchema)]
pub struct ExportOption {
    #[schema(value_type = String, format = "uuid")]
    id: Uuid,
    label: String,
}

#[derive(Serialize, ToSchema)]
pub struct ExportAssessment {
    #[schema(value_type = String, format = "uuid")]
    id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    job_id: Uuid,
    kind: String,
    title: String,
    status: String,
    invited_at: i64,
    expires_at: i64,
    #[schema(required = true)]
    started_at: Option<i64>,
    #[schema(required = true)]
    deadline_at: Option<i64>,
    #[schema(required = true)]
    finalized_at: Option<i64>,
    questions: Vec<ExportQuestion>,
    answers: Answers,
    #[serde(skip_serializing_if = "Option::is_none")]
    earned_points: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    total_points: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    passed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    knockout_flagged: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    progression: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    disc: Option<ExportDisc>,
}

#[derive(Serialize, ToSchema)]
pub struct ExportDisc {
    pub d: u16,
    pub i: u16,
    pub s: u16,
    pub c: u16,
}

impl From<ExportRow> for ExportAssessment {
    fn from(row: ExportRow) -> Self {
        let content = row.template_snapshot.0;
        let mut scored = 0;
        let mut knockouts = 0;
        let questions = content
            .questions
            .into_iter()
            .map(|question| {
                let id = question.id.to_string();
                if row.answers.get(&id).is_some() {
                    scored += usize::from(question.points > 0);
                    knockouts += usize::from(question.knockout.is_some());
                }
                ExportQuestion {
                    id,
                    prompt: question.prompt,
                    options: question
                        .options
                        .into_iter()
                        .map(|option| ExportOption {
                            id: option.id.as_uuid(),
                            label: option.label,
                        })
                        .collect(),
                }
            })
            .collect();
        let progression = row.progression.filter(|outcome| {
            (scored != 1 && knockouts != 1) || matches!(outcome.as_str(), "incomplete" | "erased")
        });
        Self {
            id: row.id,
            job_id: row.job_id,
            kind: row.kind,
            title: content.title,
            status: row.status,
            invited_at: row.invited_at,
            expires_at: row.expires_at,
            started_at: row.started_at,
            deadline_at: row.deadline_at,
            finalized_at: row.finalized_at,
            questions,
            answers: row.answers.0,
            earned_points: row.earned_points.filter(|_| scored != 1),
            total_points: row.total_points.filter(|_| scored != 1),
            passed: row.passed.filter(|_| scored != 1),
            knockout_flagged: row.knockout_flagged.filter(|_| knockouts != 1),
            progression,
            disc: row.disc.map(|Json(vector)| ExportDisc {
                d: vector.d,
                i: vector.i,
                s: vector.s,
                c: vector.c,
            }),
        }
    }
}

/// The caller holds the candidate lock. Invalidate every still-usable email link,
/// even if a later edit restores the old address. Shared links have no digest.
pub(crate) async fn email_corrected(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<(), DbError> {
    let now = crate::repo::messaging_sessions::database_now(tx).await?;
    const CORRECT: &str = "WITH locked AS (
        SELECT id, status FROM assessment_submissions
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
          AND recipient_email_sha256 IS NOT NULL
          AND (status IN ('invited','started') OR (status IN ('submitted','timed_out')
            AND $4::text::timestamptz < greatest(expires_at, finalized_at + interval '1 hour')))
        ORDER BY id FOR UPDATE
    )
    UPDATE assessment_submissions s SET
        link_version = s.link_version + 1,
        status = CASE WHEN locked.status = 'started' THEN 'cancelled' ELSE s.status END,
        cancel_reason = CASE WHEN locked.status = 'started' THEN 'recipient_changed' ELSE s.cancel_reason END,
        finalized_at = CASE WHEN locked.status = 'started' THEN $4::text::timestamptz ELSE s.finalized_at END,
        answers = CASE WHEN locked.status = 'started' THEN '{}'::jsonb ELSE s.answers END,
        answers_saved_at = CASE WHEN locked.status = 'started' THEN NULL ELSE s.answers_saved_at END,
        invitation_email = CASE WHEN s.invitation_email IN ('pending','sending')
            OR (locked.status = 'invited' AND s.invitation_email = 'sent') THEN 'recipient_changed'
            ELSE s.invitation_email END,
        claim_token = NULL, claimed_until = NULL, frozen_delivery = NULL,
        updated_at = $4::text::timestamptz
    FROM locked WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2
        AND s.candidate_id = $3 AND s.id = locked.id
    RETURNING s.id, locked.status";
    let changed: Vec<(uuid::Uuid, String)> = sqlx::query_as(&tenant_sql(CORRECT))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(now.to_string())
        .fetch_all(tx.conn())
        .await?;
    for (id, status) in changed {
        if status == "started" {
            crate::repo::audit_logs::append(
                tx,
                &NewAuditEntry {
                    business_unit_id: Some(unit),
                    actor: Actor::System,
                    subject: Subject::Candidate(candidate),
                    event: AuditEvent::Assessment {
                        action: AssessmentAction::RecipientChanged,
                        submission: AssessmentSubmissionId::from_uuid(id),
                    },
                    trace_id: None,
                    occurred_at: now,
                },
            )
            .await?;
        }
    }
    Ok(())
}

impl CandidateDataProvider for Assessments {
    fn tables(&self) -> &'static [&'static str] {
        &["assessment_submissions"]
    }

    fn export<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        _audience: &'a ExportAudience,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        Box::pin(async move {
            let locked = crate::repo::candidates::get_for_update(
                tx,
                candidate.business_unit_id,
                candidate.candidate_id,
            )
            .await?
            .ok_or(PrivacyError::NotFound)?;
            if locked.is_anonymized() {
                return Err(PrivacyError::Anonymized);
            }
            const EXPORT: &str = "SELECT id, job_id, kind, template_snapshot, status,
                (extract(epoch FROM created_at) * 1000000)::bigint AS invited_at,
                (extract(epoch FROM expires_at) * 1000000)::bigint AS expires_at,
                (extract(epoch FROM started_at) * 1000000)::bigint AS started_at,
                (extract(epoch FROM deadline_at) * 1000000)::bigint AS deadline_at,
                (extract(epoch FROM finalized_at) * 1000000)::bigint AS finalized_at,
                answers, earned_points, total_points, passed, knockout_flagged, progression,
                CASE WHEN disc_d IS NOT NULL THEN jsonb_build_object(
                    'd', disc_d, 'i', disc_i, 's', disc_s, 'c', disc_c) END AS disc
                FROM assessment_submissions
                WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
                    AND voided_at IS NULL AND results_erased_at IS NULL
                    AND (recipient_email_sha256 IS NULL OR recipient_email_sha256 = $4)
                ORDER BY created_at, id";
            let rows: Vec<ExportRow> = sqlx::query_as(&tenant_sql(EXPORT))
                .bind(tx.organization_id().as_uuid())
                .bind(candidate.business_unit_id.as_uuid())
                .bind(candidate.candidate_id.as_uuid())
                .bind(locked.email.as_deref().map(recipient_digest))
                .fetch_all(tx.conn())
                .await
                .map_err(DbError::from)?;
            let entries = rows
                .into_iter()
                .map(ExportAssessment::from)
                .collect::<Vec<_>>();
            let value =
                serde_json::to_value(entries).map_err(|error| DbError::Query(Box::new(error)))?;
            Ok(ExportSection::from_iter([("assessments".into(), value)]))
        })
    }

    fn erase<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<Vec<ObjectKey>, PrivacyError>> {
        Box::pin(async move {
            const ERASE: &str = "UPDATE assessment_submissions
                SET status = CASE WHEN status IN ('invited','started') THEN 'cancelled' ELSE status END,
                    cancel_reason = CASE WHEN status IN ('invited','started') THEN 'candidate_erased' ELSE cancel_reason END,
                    finalized_at = coalesce(finalized_at, clock_timestamp()),
                    results_erased_at = clock_timestamp(), updated_at = clock_timestamp(),
                    recipient_email_sha256 = NULL, answers = '{}'::jsonb, answers_saved_at = NULL,
                    earned_points = NULL, total_points = NULL, knockout_flagged = NULL, passed = NULL,
                    disc_d = NULL, disc_i = NULL, disc_s = NULL, disc_c = NULL,
                    progression = CASE WHEN progression IS NOT NULL THEN 'erased' END,
                    progression_transition_id = NULL,
                    invitation_email = CASE WHEN invitation_email IN ('pending','sending') THEN 'failed' ELSE invitation_email END,
                    claimed_until = NULL, claim_token = NULL, frozen_delivery = NULL
                WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
                    AND results_erased_at IS NULL";
            let scope = [
                tx.organization_id().as_uuid(),
                candidate.business_unit_id.as_uuid(),
                candidate.candidate_id.as_uuid(),
            ];
            let sql = tenant_sql(ERASE);
            let mut query = sqlx::query(&sql);
            for value in scope {
                query = query.bind(value);
            }
            query.execute(tx.conn()).await.map_err(DbError::from)?;
            #[cfg(feature = "test-support")]
            crate::testing::erasure::record_assessment_update(&sql, scope);
            Ok(Vec::new())
        })
    }
}
