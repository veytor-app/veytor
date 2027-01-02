//! Staff issuance and result reads. The caller owns the guarded transaction (§7.3).

use jiff::Timestamp;
use sqlx::types::Json;
use uuid::Uuid;

use crate::country_packs::CountryCode;
use crate::db::DbError;
use crate::ids::{
    AssessmentSubmissionId, AssessmentTemplateId, BusinessUnitId, CandidateId, JobId,
    StageAutomationRunId,
};
use crate::privacy::audit::{Actor, AssessmentAction, AuditEvent, NewAuditEntry, Subject, TraceId};
use crate::queue::{AssessmentInvitation, AssessmentQueue};
use crate::repo::{self, candidates::CreatedBy, record_query, tenant_sql};
use crate::tenancy::TenantTx;

use super::disc::DiscVector;
use super::runner::recipient_digest;
use super::scoring::Answers;
use super::templates::{self, Content, TemplateError};

#[derive(Debug, thiserror::Error)]
pub enum StaffError {
    #[error(transparent)]
    Database(#[from] DbError),
    #[error(transparent)]
    Template(#[from] TemplateError),
    #[error("assessment resource not found")]
    NotFound,
    #[error("candidate anonymized")]
    Anonymized,
    #[error("application held")]
    Held,
    #[error("assessment already sent")]
    AlreadySent(Uuid),
    #[error("invalid assessment setting")]
    Invalid(&'static str, &'static str),
    #[error("assessment finalized")]
    Finalized,
    #[error("assessment is still open")]
    NotFinal,
}

impl From<sqlx::Error> for StaffError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error.into())
    }
}

pub enum VoidReason {
    WrongRecipient,
    SentInError,
    Other,
}

impl VoidReason {
    fn as_str(&self) -> &'static str {
        match self {
            Self::WrongRecipient => "wrong_recipient",
            Self::SentInError => "sent_in_error",
            Self::Other => "other",
        }
    }
}

pub struct SendSettings {
    pub template: AssessmentTemplateId,
    pub time_limit_minutes: Option<i64>,
    pub passing_score: Option<i64>,
    pub advance_to_stage_id: Option<Uuid>,
    pub expires_in_days: Option<i64>,
}

/// The S3 guard supplies its locked run and current transition. The database
/// binds the run to this application and transition through a composite key.
pub struct AutomationSend {
    pub unit: BusinessUnitId,
    pub application: Uuid,
    pub run: StageAutomationRunId,
    pub transition: Uuid,
    pub settings: SendSettings,
}

enum Inviter {
    Staff(CreatedBy, Option<TraceId>),
    Automation {
        run: StageAutomationRunId,
        transition: Uuid,
    },
}

pub async fn send_automation(
    tx: &mut TenantTx,
    queue: &dyn AssessmentQueue,
    request: AutomationSend,
) -> Result<AssessmentSubmissionId, StaffError> {
    issue(
        tx,
        request.unit,
        queue,
        request.application,
        request.settings,
        Inviter::Automation {
            run: request.run,
            transition: request.transition,
        },
    )
    .await
}

pub struct Staff<'a> {
    pub unit: BusinessUnitId,
    pub principal: CreatedBy,
    pub trace_id: Option<TraceId>,
    pub queue: &'a dyn AssessmentQueue,
}

async fn lock_application(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: Uuid,
) -> Result<(repo::candidates::Candidate, JobId, Uuid, bool), StaffError> {
    let candidate = repo::applications::candidate_of(tx, unit, application)
        .await?
        .ok_or(StaffError::NotFound)?;
    let candidate = repo::candidates::get_for_update(tx, unit, candidate)
        .await?
        .ok_or(StaffError::NotFound)?;
    if candidate.is_anonymized() {
        return Err(StaffError::Anonymized);
    }
    const LOCK: &str = "SELECT job_id, current_stage_id, automations_held FROM applications
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 AND candidate_id = $4
        FOR SHARE";
    let (job, stage, held): (Uuid, Uuid, bool) = sqlx::query_as(&tenant_sql(LOCK))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(application)
        .bind(candidate.id.as_uuid())
        .fetch_optional(tx.conn())
        .await?
        .ok_or(StaffError::NotFound)?;
    Ok((candidate, JobId::from_uuid(job), stage, held))
}

fn expires(days: Option<i64>) -> Result<i16, StaffError> {
    match days.unwrap_or(7) {
        value @ 1..=30 => Ok(value as i16),
        _ => Err(StaffError::Invalid(
            "/expires_in_days",
            "assessment.expiry_range",
        )),
    }
}

fn has_scored_question(content: &Content) -> bool {
    content.questions.iter().any(|question| question.points > 0)
}

async fn validate_target(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    current: Uuid,
    content: &Content,
    input: &SendSettings,
) -> Result<(), StaffError> {
    let (threshold, target) = match (input.passing_score, input.advance_to_stage_id) {
        (None, None) => return Ok(()),
        (Some(threshold), Some(target)) => (threshold, target),
        _ => {
            return Err(StaffError::Invalid(
                "/passing_score",
                "assessment.progression_pair",
            ));
        }
    };
    if !has_scored_question(content) {
        return Err(StaffError::Invalid(
            "/passing_score",
            "assessment.no_passing_score",
        ));
    }
    if !(0..=100).contains(&threshold) {
        return Err(StaffError::Invalid(
            "/passing_score",
            "assessment.passing_score_range",
        ));
    }
    const TARGET: &str = "SELECT target.category = 'active' AND target.archived_at IS NULL
            AND target.position > current_stage.position
        FROM pipeline_stages target
        JOIN pipeline_stages current_stage ON current_stage.organization_id = target.organization_id
            AND current_stage.business_unit_id = target.business_unit_id AND current_stage.job_id = target.job_id
        WHERE /*tenant*/target.organization_id = $1 AND target.business_unit_id = $2
            AND target.job_id = $3 AND current_stage.id = $4 AND target.id = $5
        FOR SHARE OF target";
    let valid: Option<bool> = sqlx::query_scalar(&tenant_sql(TARGET))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(current)
        .bind(target)
        .fetch_optional(tx.conn())
        .await?;
    if valid != Some(true) {
        return Err(StaffError::Invalid(
            "/advance_to_stage_id",
            "assessment.target_not_forward",
        ));
    }
    Ok(())
}

struct LockedSubmission {
    candidate: repo::candidates::Candidate,
    job: JobId,
    status: String,
    snapshot: Content,
}

impl LockedSubmission {
    fn require_open(&self) -> Result<(), StaffError> {
        match self.status.as_str() {
            "invited" | "started" => Ok(()),
            _ => Err(StaffError::Finalized),
        }
    }
}

impl Staff<'_> {
    async fn audit(
        &self,
        tx: &mut TenantTx,
        candidate: CandidateId,
        id: AssessmentSubmissionId,
        action: AssessmentAction,
        at: Timestamp,
    ) -> Result<(), DbError> {
        repo::audit_logs::append(
            tx,
            &NewAuditEntry {
                business_unit_id: Some(self.unit),
                actor: self.principal.actor(),
                subject: Subject::Candidate(candidate),
                event: AuditEvent::Assessment {
                    action,
                    submission: id,
                },
                trace_id: self.trace_id.clone(),
                occurred_at: at,
            },
        )
        .await?;
        Ok(())
    }

    async fn lock_submission(
        &self,
        tx: &mut TenantTx,
        id: AssessmentSubmissionId,
    ) -> Result<LockedSubmission, StaffError> {
        const ROUTE: &str = "SELECT application_id FROM assessment_submissions
            WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";
        let application = sqlx::query_scalar(&tenant_sql(ROUTE))
            .bind(tx.organization_id().as_uuid())
            .bind(self.unit.as_uuid())
            .bind(id.as_uuid())
            .fetch_optional(tx.conn())
            .await?
            .ok_or(StaffError::NotFound)?;
        let (candidate, job, _, _) = lock_application(tx, self.unit, application).await?;
        const LOCK: &str = "SELECT status, template_snapshot FROM assessment_submissions
            WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
                AND application_id = $4 AND candidate_id = $5 AND job_id = $6 FOR UPDATE";
        let (status, snapshot): (String, Json<Content>) = sqlx::query_as(&tenant_sql(LOCK))
            .bind(tx.organization_id().as_uuid())
            .bind(self.unit.as_uuid())
            .bind(id.as_uuid())
            .bind(application)
            .bind(candidate.id.as_uuid())
            .bind(job.as_uuid())
            .fetch_optional(tx.conn())
            .await?
            .ok_or(StaffError::NotFound)?;
        Ok(LockedSubmission {
            candidate,
            job,
            status,
            snapshot: snapshot.0,
        })
    }

    pub async fn resend(
        &self,
        tx: &mut TenantTx,
        id: AssessmentSubmissionId,
        expires_in_days: Option<i64>,
    ) -> Result<i32, StaffError> {
        let submission = self.lock_submission(tx, id).await?;
        submission.require_open()?;
        let countries = locked_countries(self.unit, tx, submission.job).await?;
        templates::check_snapshot(&submission.snapshot, &countries)?;
        let days = expires_in_days
            .map(|days| expires(Some(days)))
            .transpose()?;
        let recipient = submission.candidate.email.as_deref().map(recipient_digest);
        let now = repo::messaging_sessions::database_now(tx).await?;
        const RESEND: &str = "UPDATE assessment_submissions
            SET link_version = link_version + 1, recipient_email_sha256 = $4,
                invitation_email = CASE WHEN $4 IS NULL THEN 'no_email' ELSE 'pending' END,
                attempts = 0, claimed_until = NULL, claim_token = NULL,
                frozen_delivery = NULL, shared_at = NULL,
                expires_at = CASE WHEN status = 'invited' AND $5::smallint IS NOT NULL
                    THEN $6::text::timestamptz + $5::smallint * interval '1 day' ELSE expires_at END,
                updated_at = $6::text::timestamptz
            WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
            RETURNING link_version";
        let version = sqlx::query_scalar(&tenant_sql(RESEND))
            .bind(tx.organization_id().as_uuid())
            .bind(self.unit.as_uuid())
            .bind(id.as_uuid())
            .bind(&recipient)
            .bind(days)
            .bind(now.to_string())
            .fetch_one(tx.conn())
            .await?;
        self.audit(
            tx,
            submission.candidate.id,
            id,
            AssessmentAction::Resent,
            now,
        )
        .await?;
        if recipient.is_some() {
            enqueue(self.queue, tx, id, version).await?;
        }
        Ok(version)
    }

    /// The caller derives the link from this version only after committing.
    pub async fn share(
        &self,
        tx: &mut TenantTx,
        id: AssessmentSubmissionId,
    ) -> Result<i32, StaffError> {
        let submission = self.lock_submission(tx, id).await?;
        submission.require_open()?;
        let now = repo::messaging_sessions::database_now(tx).await?;
        const SHARE: &str = "UPDATE assessment_submissions
            SET link_version = link_version + 1, recipient_email_sha256 = NULL,
                invitation_email = 'shared', attempts = 0, claimed_until = NULL,
                claim_token = NULL, frozen_delivery = NULL,
                shared_at = $4::text::timestamptz, updated_at = $4::text::timestamptz
            WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
            RETURNING link_version";
        let version = sqlx::query_scalar(&tenant_sql(SHARE))
            .bind(tx.organization_id().as_uuid())
            .bind(self.unit.as_uuid())
            .bind(id.as_uuid())
            .bind(now.to_string())
            .fetch_one(tx.conn())
            .await?;
        self.audit(
            tx,
            submission.candidate.id,
            id,
            AssessmentAction::LinkShared,
            now,
        )
        .await?;
        Ok(version)
    }

    pub async fn cancel(
        &self,
        tx: &mut TenantTx,
        id: AssessmentSubmissionId,
    ) -> Result<(), StaffError> {
        let submission = self.lock_submission(tx, id).await?;
        submission.require_open()?;
        let now = repo::messaging_sessions::database_now(tx).await?;
        const CANCEL: &str = "UPDATE assessment_submissions
            SET status = 'cancelled', cancel_reason = 'staff', finalized_at = $4::text::timestamptz,
                updated_at = $4::text::timestamptz,
                invitation_email = CASE WHEN invitation_email IN ('pending', 'sending')
                    THEN 'failed' ELSE invitation_email END,
                claimed_until = NULL, claim_token = NULL, frozen_delivery = NULL
            WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";
        sqlx::query(&tenant_sql(CANCEL))
            .bind(tx.organization_id().as_uuid())
            .bind(self.unit.as_uuid())
            .bind(id.as_uuid())
            .bind(now.to_string())
            .execute(tx.conn())
            .await?;
        self.audit(
            tx,
            submission.candidate.id,
            id,
            AssessmentAction::Cancelled,
            now,
        )
        .await?;
        Ok(())
    }

    /// Keep the recorded result for retention while the staff projection withholds it.
    pub async fn void(
        &self,
        tx: &mut TenantTx,
        id: AssessmentSubmissionId,
        reason: VoidReason,
    ) -> Result<(), StaffError> {
        let submission = self.lock_submission(tx, id).await?;
        match submission.status.as_str() {
            "submitted" | "timed_out" => {}
            "invited" | "started" => return Err(StaffError::NotFinal),
            _ => return Err(StaffError::Finalized),
        }
        let now = repo::messaging_sessions::database_now(tx).await?;
        const VOID: &str = "UPDATE assessment_submissions
            SET status = 'cancelled', cancel_reason = 'staff_voided',
                voided_at = $4::text::timestamptz, updated_at = $4::text::timestamptz,
                voided_by = $5::jsonb, void_reason = $6
            WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";
        sqlx::query(&tenant_sql(VOID))
            .bind(tx.organization_id().as_uuid())
            .bind(self.unit.as_uuid())
            .bind(id.as_uuid())
            .bind(now.to_string())
            .bind(self.principal.to_json())
            .bind(reason.as_str())
            .execute(tx.conn())
            .await?;
        const SKIP: &str =
            "UPDATE stage_automation_runs SET status='skipped', outcome_code='result_voided',
            completed_at=$4::text::timestamptz
            WHERE /*tenant*/organization_id=$1 AND business_unit_id=$2 AND status='pending'
              AND transition_id=(SELECT progression_transition_id FROM assessment_submissions
                WHERE organization_id=$1 AND business_unit_id=$2 AND id=$3)";
        sqlx::query(&tenant_sql(SKIP))
            .bind(tx.organization_id().as_uuid())
            .bind(self.unit.as_uuid())
            .bind(id.as_uuid())
            .bind(now.to_string())
            .execute(tx.conn())
            .await?;
        self.audit(
            tx,
            submission.candidate.id,
            id,
            AssessmentAction::Voided,
            now,
        )
        .await?;
        Ok(())
    }

    pub async fn send(
        &self,
        tx: &mut TenantTx,
        application: Uuid,
        input: SendSettings,
    ) -> Result<AssessmentSubmissionId, StaffError> {
        issue(
            tx,
            self.unit,
            self.queue,
            application,
            input,
            Inviter::Staff(self.principal, self.trace_id.clone()),
        )
        .await
    }
}

async fn enqueue(
    queue: &dyn AssessmentQueue,
    tx: &mut TenantTx,
    id: AssessmentSubmissionId,
    version: i32,
) -> Result<(), DbError> {
    let input = AssessmentInvitation {
        organization_id: tx.organization_id().as_uuid(),
        submission_id: id.as_uuid(),
        signing_generation: 1,
        link_version: version,
    };
    queue.invite(tx.conn(), input).await
}

async fn locked_countries(
    unit: BusinessUnitId,
    tx: &mut TenantTx,
    job: JobId,
) -> Result<[CountryCode; 2], StaffError> {
    let job = repo::jobs::get_for_share(tx, unit, job)
        .await?
        .ok_or(StaffError::NotFound)?;
    let country = repo::business_units::country_code_for_share(tx, unit)
        .await?
        .and_then(|code| CountryCode::parse(&code))
        .ok_or(StaffError::NotFound)?;
    Ok([country, job.content.location.country])
}

async fn issue(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    queue: &dyn AssessmentQueue,
    application: Uuid,
    mut input: SendSettings,
    inviter: Inviter,
) -> Result<AssessmentSubmissionId, StaffError> {
    let (candidate, job, stage, held) = lock_application(tx, unit, application).await?;
    if held {
        return Err(StaffError::Held);
    }
    let countries = locked_countries(unit, tx, job).await?;
    let template = templates::for_send(tx, unit, input.template, &countries).await?;
    let days = expires(input.expires_in_days)?;
    let minutes = input
        .time_limit_minutes
        .or(template.content.time_limit_minutes.map(i64::from));
    if minutes.is_some_and(|value| !(1..=480).contains(&value)) {
        return Err(StaffError::Invalid(
            "/time_limit_minutes",
            "assessment.time_limit_range",
        ));
    }
    match &inviter {
        Inviter::Staff(..) => {
            validate_target(tx, unit, job, stage, &template.content, &input).await?;
        }
        // A run always sends: the settings were checked at save, and what changed since is
        // decided at finalization. Without a scored question there is no score to keep.
        Inviter::Automation { .. } => {
            if !has_scored_question(&template.content) {
                input.passing_score = None;
                input.advance_to_stage_id = None;
            }
        }
    }
    let history = repo::applications::history(tx, unit, job, application).await?;
    let transition = history
        .first()
        .filter(|row| row.to_stage_id == stage)
        .ok_or(StaffError::NotFound)?;
    let (actor, trace_id, invited_by, run) = match inviter {
        Inviter::Staff(principal, trace_id) => {
            (principal.actor(), trace_id, principal.to_json(), None)
        }
        Inviter::Automation {
            run,
            transition: expected,
        } => {
            if transition.id.as_uuid() != expected {
                return Err(StaffError::NotFound);
            }
            (
                Actor::System,
                None,
                serde_json::json!({"kind":"automation","id":run}).to_string(),
                Some(run.as_uuid()),
            )
        }
    };
    let id = AssessmentSubmissionId::new();
    let recipient = candidate.email.as_deref().map(recipient_digest);
    let now = repo::messaging_sessions::database_now(tx).await?;
    const INSERT: &str = "INSERT INTO assessment_submissions
            (organization_id, business_unit_id, id, job_id, application_id, candidate_id, template_id,
             kind, template_snapshot, time_limit_minutes, passing_score, advance_to_stage_id,
             invited_stage_id, invited_transition_id, expires_at, recipient_email_sha256,
             invitation_email, invited_by, automation_run_id, created_at, updated_at)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,
                $15::text::timestamptz + $16::smallint * interval '1 day', $17,
                CASE WHEN $17 IS NULL THEN 'no_email' ELSE 'pending' END,
                $18::jsonb, $19, $15::text::timestamptz, $15::text::timestamptz)
            ON CONFLICT (application_id, template_id) WHERE status NOT IN ('expired','cancelled')
            DO NOTHING";
    record_query(INSERT);
    let result = sqlx::query(INSERT)
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .bind(job.as_uuid())
        .bind(application)
        .bind(candidate.id.as_uuid())
        .bind(input.template.as_uuid())
        .bind(template.kind.as_str())
        .bind(Json(&template.content))
        .bind(minutes.map(|m| m as i16))
        .bind(input.passing_score.map(|p| p as i16))
        .bind(input.advance_to_stage_id)
        .bind(stage)
        .bind(transition.id.as_uuid())
        .bind(now.to_string())
        .bind(days)
        .bind(&recipient)
        .bind(invited_by)
        .bind(run)
        .execute(tx.conn())
        .await?;
    if result.rows_affected() == 0 {
        const EXISTING: &str = "SELECT id FROM assessment_submissions
                WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND application_id = $3
                    AND template_id = $4 AND status NOT IN ('expired','cancelled')";
        let existing = sqlx::query_scalar(&tenant_sql(EXISTING))
            .bind(tx.organization_id().as_uuid())
            .bind(unit.as_uuid())
            .bind(application)
            .bind(input.template.as_uuid())
            .fetch_one(tx.conn())
            .await?;
        return Err(StaffError::AlreadySent(existing));
    }
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor,
            trace_id,
            occurred_at: now,
            subject: Subject::Candidate(candidate.id),
            event: AuditEvent::Assessment {
                action: AssessmentAction::Sent,
                submission: id,
            },
        },
    )
    .await?;
    if recipient.is_some() {
        enqueue(queue, tx, id, 1).await?;
    }
    Ok(id)
}

#[derive(sqlx::FromRow)]
pub struct Submission {
    pub id: Uuid,
    pub application_id: Uuid,
    pub candidate_id: Uuid,
    pub full_name: Option<String>,
    pub template_id: Uuid,
    pub kind: String,
    pub template_snapshot: Json<Content>,
    pub status: String,
    pub cancel_reason: Option<String>,
    pub invited_by: serde_json::Value,
    pub invited_at: i64,
    pub expires_at: i64,
    pub link_version: i32,
    pub started_at: Option<i64>,
    pub deadline_at: Option<i64>,
    pub finalized_at: Option<i64>,
    pub time_limit_minutes: Option<i16>,
    pub invited_stage_id: Uuid,
    pub passing_score: Option<i16>,
    pub advance_to_stage_id: Option<Uuid>,
    pub invitation_email: String,
    pub earned_points: Option<i32>,
    pub total_points: Option<i32>,
    pub knockout_flagged: Option<bool>,
    pub passed: Option<bool>,
    pub results_erased: bool,
    pub results_voided: bool,
    pub progression: Option<String>,
    pub progression_transition_id: Option<Uuid>,
    pub disc: Option<Json<DiscVector>>,
    pub ideal_disc: Option<Json<DiscVector>>,
    pub answers: Json<Answers>,
}

/// Withhold result columns at the query boundary, even from the staff detail projection.
pub async fn read(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: Option<Uuid>,
    submission: Option<AssessmentSubmissionId>,
) -> Result<Vec<Submission>, StaffError> {
    const READ: &str = "SELECT s.id, s.application_id, s.candidate_id, c.full_name, s.template_id,
        s.kind, s.template_snapshot, s.status, s.cancel_reason, s.invited_by,
        (extract(epoch FROM s.created_at) * 1000000)::bigint AS invited_at,
        (extract(epoch FROM s.expires_at) * 1000000)::bigint AS expires_at,
        s.link_version, (extract(epoch FROM s.started_at) * 1000000)::bigint AS started_at,
        (extract(epoch FROM s.deadline_at) * 1000000)::bigint AS deadline_at,
        (extract(epoch FROM s.finalized_at) * 1000000)::bigint AS finalized_at,
        s.time_limit_minutes, s.invited_stage_id, s.passing_score, s.advance_to_stage_id, s.invitation_email,
        CASE WHEN visible THEN s.earned_points END AS earned_points,
        CASE WHEN visible THEN s.total_points END AS total_points,
        CASE WHEN visible THEN s.knockout_flagged END AS knockout_flagged,
        CASE WHEN visible THEN s.passed END AS passed,
        s.results_erased_at IS NOT NULL AS results_erased, s.voided_at IS NOT NULL AS results_voided,
        CASE WHEN s.results_erased_at IS NOT NULL THEN 'erased' WHEN s.voided_at IS NOT NULL THEN 'voided'
            ELSE s.progression END AS progression, s.progression_transition_id,
        CASE WHEN visible AND s.disc_d IS NOT NULL THEN jsonb_build_object(
            'd',s.disc_d,'i',s.disc_i,'s',s.disc_s,'c',s.disc_c) END AS disc,
        j.ideal_disc_vector AS ideal_disc,
        CASE WHEN visible AND $4::uuid IS NOT NULL THEN s.answers ELSE '{}'::jsonb END AS answers
        FROM assessment_submissions s
        JOIN candidates c ON c.organization_id = s.organization_id AND c.business_unit_id = s.business_unit_id AND c.id = s.candidate_id
        JOIN jobs j ON j.organization_id = s.organization_id AND j.business_unit_id = s.business_unit_id AND j.id = s.job_id
        CROSS JOIN LATERAL (SELECT s.voided_at IS NULL AND s.results_erased_at IS NULL AS visible) visibility
        WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2
            AND ($3::uuid IS NULL OR s.application_id = $3) AND ($4::uuid IS NULL OR s.id = $4)
        ORDER BY s.created_at DESC, s.id DESC";
    if let Some(id) = application {
        repo::applications::candidate_of(tx, unit, id)
            .await?
            .ok_or(StaffError::NotFound)?;
    }
    let rows = sqlx::query_as(&tenant_sql(READ))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(application)
        .bind(submission.map(AssessmentSubmissionId::as_uuid))
        .fetch_all(tx.conn())
        .await?;
    Ok(rows)
}

pub async fn detail(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: AssessmentSubmissionId,
) -> Result<Submission, StaffError> {
    read(tx, unit, None, Some(id))
        .await?
        .pop()
        .ok_or(StaffError::NotFound)
}
