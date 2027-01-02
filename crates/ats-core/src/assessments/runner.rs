//! Candidate reads use a verified issuance and one guarded tenant transaction (ADR 0013 A1).
//! Only the system lookup can resolve a tenant from a submission ID.

use std::net::IpAddr;
use std::time::Duration;

use jiff::Timestamp;
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, types::Json};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::auth::throttle::ip_key;
use crate::country_packs::{CountryCode, CountryPackRegistry, NoticeLocale};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, JobId, OrganizationId};
use crate::repo::{self, from_micros, job_gate, record_query, tenant_sql};
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

use super::credential::{AssessmentLinkKey, VerifiedCredential};
use super::deadline::{Deadline, Status};
use super::progression::{self, LockedPipeline, Progression};
use super::runner_items::{self, RunnerItem};
use super::scoring::{Answer, Answers};
use super::templates::{Content, DISC_INSTRUMENT, TemplateKind};
use crate::ids::{ApplicationId, AssessmentSubmissionId, PipelineStageId, StageTransitionId};
use crate::pipeline::applications::{self, ApplicationError, Move, MoveItem, MovePrincipal};
use crate::pipeline::automations::StageEntryDispatch;
use crate::privacy::audit::{Actor, AssessmentAction, AuditEvent, NewAuditEntry, Subject};
use crate::queue::{AssessmentFinalization, AssessmentQueue};

#[derive(Serialize, ToSchema)]
pub struct RunnerState {
    pub organization_name: String,
    pub business_unit_name: String,
    pub job_title: String,
    pub locale: String,
    pub status: Status,
    pub assessment: RunnerAssessment,
    pub notice: RunnerNotice,
    #[schema(format = "date-time")]
    pub expires_at: String,
    #[schema(required = true, format = "date-time")]
    pub started_at: Option<String>,
    #[schema(required = true, format = "date-time")]
    pub deadline_at: Option<String>,
    #[schema(format = "date-time")]
    pub server_now: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub items: Option<Vec<RunnerItem>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answers: Option<Answers>,
}

#[derive(Serialize, ToSchema)]
pub struct RunnerAssessment {
    pub kind: String,
    pub title: String,
    pub instructions: String,
    #[schema(required = true)]
    pub time_limit_minutes: Option<u16>,
    pub item_count: usize,
    #[schema(required = true)]
    pub instrument: Option<&'static str>,
}

#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct RunnerNotice {
    pub version: u32,
    pub sha256: String,
    pub text: String,
}

#[derive(Serialize, ToSchema)]
pub struct SubmitStatus {
    pub status: Status,
    #[schema(required = true, format = "date-time")]
    pub deadline_at: Option<String>,
    #[schema(format = "date-time")]
    pub server_now: String,
}

#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    #[error("invalid assessment link")]
    Invalid,
    #[error("assessment notice changed")]
    NoticeChanged(RunnerNotice),
    #[error("assessment finalized")]
    Finalized,
    #[error("assessment not started")]
    NotStarted,
    #[error("assessment time over")]
    TimeOver,
    #[error("invalid assessment answer")]
    InvalidAnswer,
    #[error("assessment busy")]
    Busy,
    #[error("assessment rate limit")]
    Limited(Duration),
    #[error(transparent)]
    Database(#[from] DbError),
}

impl From<sqlx::Error> for RunnerError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error.into())
    }
}

pub fn recipient_digest(email: &str) -> String {
    format!("{:x}", Sha256::digest(email.to_lowercase().as_bytes()))
}

async fn lookup_runner_scope(
    pool: &PgPool,
    credential: &VerifiedCredential,
) -> Result<(TenantScope, BusinessUnitId), RunnerError> {
    const LOOKUP: &str =
        "SELECT organization_id, business_unit_id FROM assessment_submissions WHERE id = $1";
    let mut tx = SystemTx::begin(pool).await?;
    record_query(LOOKUP);
    let scope: Option<(Uuid, Uuid)> = sqlx::query_as(LOOKUP)
        .bind(credential.submission_id())
        .fetch_optional(tx.conn())
        .await?;
    tx.commit().await?;
    let (organization, unit) = scope.ok_or(RunnerError::Invalid)?;
    Ok((
        TenantScope::new(OrganizationId::from_uuid(organization)),
        BusinessUnitId::from_uuid(unit),
    ))
}

#[derive(sqlx::FromRow)]
struct Binding {
    status: String,
    link_version: i32,
    recipient_email_sha256: Option<String>,
    expires_at: i64,
    finalized_at: Option<i64>,
    deadline_at: Option<i64>,
}

#[derive(Clone, Copy, PartialEq)]
enum Access {
    Validate,
    Read,
    Start,
    Save,
    Submit,
    Timeout,
    Background,
}

// A scoped test clock lets concurrent requests sample different instants without
// changing the database clock for other tests or exposing a runtime setting.
#[cfg(feature = "test-support")]
tokio::task_local! {
    static TEST_TIME: Timestamp;
    static RECEIPT: std::cell::RefCell<Option<(
        tokio::sync::oneshot::Sender<i32>, tokio::sync::oneshot::Receiver<()>
    )>>;
}

#[cfg(feature = "test-support")]
pub async fn at_test_time<T>(at: Timestamp, operation: impl std::future::Future<Output = T>) -> T {
    TEST_TIME.scope(at, operation).await
}

/// Pause just after receipt to observe admission before any tenant row lock.
#[cfg(feature = "test-support")]
pub async fn pause_after_receipt<T>(
    received: tokio::sync::oneshot::Sender<i32>,
    resume: tokio::sync::oneshot::Receiver<()>,
    operation: impl std::future::Future<Output = T>,
) -> T {
    RECEIPT
        .scope(std::cell::RefCell::new(Some((received, resume))), operation)
        .await
}

async fn database_now(tx: &mut TenantTx) -> Result<Timestamp, DbError> {
    #[cfg(feature = "test-support")]
    if let Ok(at) = TEST_TIME.try_with(|at| *at) {
        return Ok(at);
    }
    repo::messaging_sessions::database_now(tx).await
}

async fn begin(
    pool: &PgPool,
    scope: &TenantScope,
    timeout: Duration,
) -> Result<TenantTx, RunnerError> {
    Ok(TenantTx::begin_guarded(pool, scope, timeout).await?)
}

async fn admit(
    tx: &mut TenantTx,
    submission: Uuid,
    access: Access,
) -> Result<Option<Timestamp>, RunnerError> {
    let cutoff = "SELECT pg_advisory_xact_lock_shared(hashtextextended('assessments.cutoff:' || $1::text, 0))";
    match access {
        Access::Validate | Access::Read | Access::Start => return Ok(None),
        Access::Timeout => {
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('assessments.cutoff:' || $1::text, 0))")
                .bind(submission).execute(tx.conn()).await?;
            return Ok(None);
        }
        Access::Background => {
            let acquired: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended('assessments.cutoff:' || $1::text, 0))")
                .bind(submission).fetch_one(tx.conn()).await?;
            if !acquired {
                return Err(RunnerError::Busy);
            }
            return Ok(None);
        }
        Access::Save | Access::Submit => {
            sqlx::query(cutoff)
                .bind(submission)
                .execute(tx.conn())
                .await?;
        }
    }
    if access == Access::Save {
        sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended('assessments.order:' || $1::text, 0))")
            .bind(submission).execute(tx.conn()).await?;
    }
    let received = database_now(tx).await?;
    #[cfg(feature = "test-support")]
    if let Ok(Some((notify, resume))) = RECEIPT.try_with(|slot| slot.borrow_mut().take()) {
        let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(tx.conn())
            .await?;
        notify.send(pid).expect("receipt observer");
        resume.await.expect("release the registered write");
    }
    if access == Access::Submit {
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtextextended('assessments.order:' || $1::text, 0))",
        )
        .bind(submission)
        .execute(tx.conn())
        .await?;
    }
    Ok(Some(received))
}

struct AssessmentContext {
    received: Option<Timestamp>,
    candidate: CandidateId,
    expires: Timestamp,
    tx: TenantTx,
    unit: BusinessUnitId,
    submission: Uuid,
    locale: NoticeLocale,
    status: Status,
    deadline: Option<Timestamp>,
    now: Timestamp,
}

impl AssessmentContext {
    async fn read(
        pool: &PgPool,
        credential: &VerifiedCredential,
        lock_timeout: Duration,
        access: Access,
    ) -> Result<Self, RunnerError> {
        let (scope, unit) = lookup_runner_scope(pool, credential).await?;
        Self::locked(
            pool,
            scope,
            unit,
            credential.submission_id(),
            Some(credential.link_version()),
            lock_timeout,
            access,
        )
        .await
    }

    async fn locked(
        pool: &PgPool,
        scope: TenantScope,
        unit: BusinessUnitId,
        submission: Uuid,
        version: Option<i32>,
        lock_timeout: Duration,
        access: Access,
    ) -> Result<Self, RunnerError> {
        let mut tx = begin(pool, &scope, lock_timeout).await?;
        let received = admit(&mut tx, submission, access).await?;
        const CANDIDATE: &str = "SELECT candidate_id, application_id FROM assessment_submissions
            WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";
        let (candidate, application): (Uuid, Uuid) = sqlx::query_as(&tenant_sql(CANDIDATE))
            .bind(scope.organization_id().as_uuid())
            .bind(unit.as_uuid())
            .bind(submission)
            .fetch_optional(tx.conn())
            .await?
            .ok_or(RunnerError::Invalid)?;
        let candidate_id = CandidateId::from_uuid(candidate);
        let finalizing = matches!(
            access,
            Access::Submit | Access::Timeout | Access::Background
        );
        let candidate = if access == Access::Validate {
            repo::candidates::get(&mut tx, unit, candidate_id).await?
        } else if finalizing {
            repo::candidates::get_for_update(&mut tx, unit, candidate_id).await?
        } else {
            repo::candidates::get_for_share(&mut tx, unit, candidate_id).await?
        }
        .filter(|row| !row.is_anonymized())
        .ok_or(RunnerError::Invalid)?;
        if finalizing {
            const APPLICATION: &str =
                "SELECT id FROM applications WHERE /*tenant*/organization_id=$1
                AND business_unit_id=$2 AND id=$3 AND candidate_id=$4 FOR UPDATE";
            sqlx::query(&tenant_sql(APPLICATION))
                .bind(scope.organization_id().as_uuid())
                .bind(unit.as_uuid())
                .bind(application)
                .bind(candidate_id.as_uuid())
                .fetch_one(tx.conn())
                .await?;
        }
        const BINDING: &str = "SELECT status, link_version, recipient_email_sha256,
            (extract(epoch FROM expires_at) * 1000000)::bigint AS expires_at,
            (extract(epoch FROM finalized_at) * 1000000)::bigint AS finalized_at,
            (extract(epoch FROM deadline_at) * 1000000)::bigint AS deadline_at
            FROM assessment_submissions
            WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
                AND candidate_id = $4 AND signing_generation = 1 AND results_erased_at IS NULL
            ";
        let lock = match access {
            Access::Validate => "",
            Access::Read => "FOR SHARE",
            _ => "FOR UPDATE",
        };
        let query = format!("{} {lock}", tenant_sql(BINDING));
        let binding: Binding = sqlx::query_as(&query)
            .bind(scope.organization_id().as_uuid())
            .bind(unit.as_uuid())
            .bind(submission)
            .bind(candidate.id.as_uuid())
            .fetch_optional(tx.conn())
            .await?
            .ok_or(RunnerError::Invalid)?;
        let now = database_now(&mut tx).await?;
        let status = Status::from_db(&binding.status).ok_or(RunnerError::Invalid)?;
        if version.is_some_and(|version| {
            version != binding.link_version
                || !status.accepts(
                    now,
                    from_micros(binding.expires_at),
                    binding.finalized_at.map(from_micros),
                )
        }) || binding.recipient_email_sha256.is_some_and(|bound| {
            candidate.email.as_deref().map(recipient_digest).as_ref() != Some(&bound)
        }) {
            return Err(RunnerError::Invalid);
        }
        Ok(Self {
            tx,
            unit,
            submission,
            received,
            candidate: candidate.id,
            expires: from_micros(binding.expires_at),
            locale: candidate.locale,
            status,
            deadline: binding.deadline_at.map(from_micros),
            now,
        })
    }

    async fn limit(
        &mut self,
        budget: &str,
        per_minute: i32,
        per_hour: i32,
    ) -> Result<(), RunnerError> {
        for (seconds, limit) in [(60u64, per_minute), (3600, per_hour)] {
            if limit == 0 {
                continue;
            }
            let mut hash = Sha256::new();
            hash.update(b"veytor.assessments.v1\0");
            hash.update(self.tx.organization_id().as_uuid().as_bytes());
            hash.update(self.submission.as_bytes());
            hash.update(budget.as_bytes());
            hash.update(seconds.to_be_bytes());
            crate::offers::access::take(
                self.tx.conn(),
                hash.finalize().into(),
                limit,
                Duration::from_secs(seconds),
                self.now,
            )
            .await?
            .map_err(RunnerError::Limited)?;
        }
        Ok(())
    }
}

async fn authenticate(
    pool: &PgPool,
    key: &AssessmentLinkKey,
    token: &str,
    ip: IpAddr,
    lock_timeout: Duration,
    access: Access,
) -> Result<AssessmentContext, RunnerError> {
    let result = match key.verify(token) {
        Some(credential) => AssessmentContext::read(pool, &credential, lock_timeout, access).await,
        None => Err(RunnerError::Invalid),
    };
    if matches!(result, Err(RunnerError::Invalid)) {
        let mut hash = Sha256::new();
        hash.update(b"veytor.assessments.invalid.v1\0");
        hash.update(ip_key(ip));
        crate::offers::access::take(
            pool,
            hash.finalize().into(),
            120,
            Duration::from_secs(60),
            Timestamp::now(),
        )
        .await?
        .map_err(RunnerError::Limited)?;
    }
    result
}

pub async fn submit_status(
    pool: &PgPool,
    key: &AssessmentLinkKey,
    token: &str,
    ip: IpAddr,
    lock_timeout: Duration,
) -> Result<SubmitStatus, RunnerError> {
    let mut context = authenticate(pool, key, token, ip, lock_timeout, Access::Read).await?;
    context.limit("submit-status", 12, 120).await?;
    let response = SubmitStatus {
        status: context.status,
        deadline_at: context.deadline.map(|at| at.to_string()),
        server_now: context.now.to_string(),
    };
    context.tx.commit().await?;
    Ok(response)
}

#[derive(sqlx::FromRow)]
struct Page {
    organization_name: String,
    slug: String,
    business_unit_name: String,
    country_code: String,
    job_title: String,
    kind: String,
    template_snapshot: Json<Content>,
    time_limit_minutes: Option<i16>,
    started_at: Option<i64>,
    expires_at: i64,
    answers: Json<Answers>,
}

impl AssessmentContext {
    async fn state(&mut self, origin: &str) -> Result<RunnerState, RunnerError> {
        const PAGE: &str = "SELECT o.name AS organization_name, o.slug, u.name AS business_unit_name,
            u.country_code, j.title AS job_title, s.kind, s.template_snapshot, s.time_limit_minutes,
            (extract(epoch FROM s.started_at) * 1000000)::bigint AS started_at,
            (extract(epoch FROM s.expires_at) * 1000000)::bigint AS expires_at, s.answers
            FROM assessment_submissions s
            JOIN organizations o ON o.id = s.organization_id
            JOIN business_units u ON u.organization_id = s.organization_id AND u.id = s.business_unit_id
            JOIN jobs j ON j.organization_id = s.organization_id AND j.business_unit_id = s.business_unit_id AND j.id = s.job_id
            WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2 AND s.id = $3";
        let page: Page = sqlx::query_as(&tenant_sql(PAGE))
            .bind(self.tx.organization_id().as_uuid())
            .bind(self.unit.as_uuid())
            .bind(self.submission)
            .fetch_one(self.tx.conn())
            .await?;
        let kind = TemplateKind::parse(&page.kind).ok_or(RunnerError::Invalid)?;
        let content = page.template_snapshot.0;
        let time_limit_minutes = page.time_limit_minutes.map(|minutes| minutes as u16);
        let portal = format!(
            "{}{}",
            origin.trim_end_matches('/'),
            crate::portal::portal_path(&page.slug)
        );
        let country = CountryCode::parse(&page.country_code).ok_or(RunnerError::Invalid)?;
        let notice = notice(country, self.locale, time_limit_minutes, &portal);
        let active = self.status == Status::Started;
        let items = active.then(|| runner_items::items(kind, &content.questions));
        let item_count = if kind == TemplateKind::Disc {
            super::disc::BLOCK_COUNT
        } else {
            content.questions.len()
        };
        Ok(RunnerState {
            organization_name: page.organization_name,
            business_unit_name: page.business_unit_name,
            job_title: page.job_title,
            locale: self.locale.as_str().to_owned(),
            status: self.status,
            assessment: RunnerAssessment {
                kind: page.kind,
                title: content.title,
                instructions: content.instructions,
                time_limit_minutes,
                item_count,
                instrument: (kind == TemplateKind::Disc).then_some(DISC_INSTRUMENT),
            },
            notice,
            expires_at: from_micros(page.expires_at).to_string(),
            started_at: page.started_at.map(|at| from_micros(at).to_string()),
            deadline_at: self.deadline.map(|at| at.to_string()),
            server_now: self.now.to_string(),
            items,
            answers: active.then_some(page.answers.0),
        })
    }
}

pub async fn current(
    pool: &PgPool,
    key: &AssessmentLinkKey,
    token: &str,
    ip: IpAddr,
    lock_timeout: Duration,
    origin: &str,
) -> Result<RunnerState, RunnerError> {
    let mut context = authenticate(pool, key, token, ip, lock_timeout, Access::Read).await?;
    context.limit("current", 12, 360).await?;
    let state = context.state(origin).await?;
    context.tx.commit().await?;
    Ok(state)
}

fn notice(
    country: CountryCode,
    locale: NoticeLocale,
    minutes: Option<u16>,
    portal: &str,
) -> RunnerNotice {
    let pack = CountryPackRegistry::for_country(country);
    let template = pack.assessment_notice(locale);
    let timing = pack.assessment_timing(locale, minutes);
    let text = template
        .replace("{timing}", &timing)
        .replace("{portal}", portal);
    RunnerNotice {
        version: 1,
        sha256: format!("{:x}", Sha256::digest(text.as_bytes())),
        text,
    }
}
pub struct Runner<'a> {
    pub stage_entry: &'a dyn StageEntryDispatch,
    pub pool: &'a PgPool,
    pub key: &'a AssessmentLinkKey,
    pub token: &'a str,
    pub ip: IpAddr,
    pub lock_timeout: Duration,
    pub origin: &'a str,
}

impl Runner<'_> {
    pub async fn start(
        &self,
        queue: &dyn AssessmentQueue,
        version: u32,
        sha256: &str,
    ) -> Result<RunnerState, RunnerError> {
        let mut context = authenticate(
            self.pool,
            self.key,
            self.token,
            self.ip,
            self.lock_timeout,
            Access::Start,
        )
        .await?;
        context.limit("editing", 0, 600).await?;
        let mut state = context.state(self.origin).await?;
        match context.status {
            Status::Started => {}
            Status::Invited => {
                if state.notice.version != version || state.notice.sha256 != sha256 {
                    context.tx.commit().await?;
                    return Err(RunnerError::NoticeChanged(state.notice));
                }
                let deadline = Deadline::at_start(
                    context.now,
                    context.expires,
                    state.assessment.time_limit_minutes,
                );
                const START: &str = "UPDATE assessment_submissions SET status='started',
                    started_at=$4::text::timestamptz, updated_at=$4::text::timestamptz,
                    deadline_at=$5::text::timestamptz, notice_version=$6, notice_sha256=$7
                    WHERE /*tenant*/organization_id=$1 AND business_unit_id=$2 AND id=$3 AND status='invited'";
                let organization_id = context.tx.organization_id().as_uuid();
                sqlx::query(&tenant_sql(START))
                    .bind(organization_id)
                    .bind(context.unit.as_uuid())
                    .bind(context.submission)
                    .bind(context.now.to_string())
                    .bind(deadline.at().to_string())
                    .bind(version as i32)
                    .bind(sha256)
                    .execute(context.tx.conn())
                    .await?;
                queue
                    .finalize(
                        context.tx.conn(),
                        AssessmentFinalization {
                            organization_id,
                            submission_id: context.submission,
                        },
                        deadline.cutoff(),
                    )
                    .await?;
                context
                    .audit(
                        AssessmentAction::Started,
                        Actor::Candidate(context.candidate),
                    )
                    .await?;
                context.status = Status::Started;
                context.deadline = Some(deadline.at());
                state = context.state(self.origin).await?;
            }
            _ => {
                context.tx.commit().await?;
                return Err(RunnerError::Finalized);
            }
        }
        context.tx.commit().await?;
        Ok(state)
    }
}

impl AssessmentContext {
    async fn audit(&mut self, action: AssessmentAction, actor: Actor) -> Result<(), RunnerError> {
        repo::audit_logs::append(
            &mut self.tx,
            &NewAuditEntry {
                business_unit_id: Some(self.unit),
                actor,
                subject: Subject::Candidate(self.candidate),
                event: AuditEvent::Assessment {
                    action,
                    submission: AssessmentSubmissionId::from_uuid(self.submission),
                },
                trace_id: None,
                occurred_at: self.now,
            },
        )
        .await?;
        Ok(())
    }
}
#[derive(Serialize, ToSchema)]
pub struct SavedAnswer {
    #[schema(format = "date-time")]
    pub saved_at: String,
    #[schema(format = "date-time")]
    pub deadline_at: String,
    #[schema(format = "date-time")]
    pub server_now: String,
    pub revision: u64,
}

impl Runner<'_> {
    async fn write<'a>(
        &self,
        access: Access,
        answers: impl IntoIterator<Item = (&'a str, &'a Answer)>,
    ) -> Result<AssessmentContext, RunnerError> {
        // Charge a verified issuance before taking any entity locks. Commit the
        // charge separately so a rejected body or a rolled-back write costs one use.
        let mut validation = authenticate(
            self.pool,
            self.key,
            self.token,
            self.ip,
            self.lock_timeout,
            Access::Validate,
        )
        .await?;
        match access {
            Access::Save => validation.limit("editing", 0, 600).await?,
            Access::Submit => validation.limit("submit", 12, 120).await?,
            _ => unreachable!(),
        }
        let status = validation.status;
        let attempt = if status == Status::Started {
            Some(validation.attempt().await?)
        } else {
            None
        };
        validation.tx.commit().await?;
        let Some(attempt) = attempt else {
            return Err(if status == Status::Invited {
                RunnerError::NotStarted
            } else {
                RunnerError::Finalized
            });
        };
        let kind = attempt.kind()?;
        for (item, answer) in answers {
            answer
                .validate(kind, &attempt.template_snapshot.0.questions, item)
                .map_err(|_| RunnerError::InvalidAnswer)?;
        }

        // Recheck the binding and state after admission. Only this transaction
        // reads the authoritative revisions and decides whether to finalize.
        let context = authenticate(
            self.pool,
            self.key,
            self.token,
            self.ip,
            self.lock_timeout,
            access,
        )
        .await?;
        match context.status {
            Status::Invited => return Err(RunnerError::NotStarted),
            Status::Started => {}
            _ => return Err(RunnerError::Finalized),
        }
        let deadline = Deadline::stored(context.deadline.ok_or(RunnerError::Invalid)?);
        if deadline.is_late(context.received.ok_or(RunnerError::Invalid)?) {
            context.tx.rollback().await?;
            let mut timeout = authenticate(
                self.pool,
                self.key,
                self.token,
                self.ip,
                self.lock_timeout,
                Access::Timeout,
            )
            .await?;
            if timeout.status != Status::Started {
                return Err(RunnerError::Finalized);
            }
            if !Deadline::stored(timeout.deadline.ok_or(RunnerError::Invalid)?).is_late(timeout.now)
            {
                return Err(RunnerError::Busy);
            }
            timeout.finish(None, Some(self.stage_entry)).await?;
            timeout.tx.commit().await?;
            return Err(RunnerError::TimeOver);
        }
        Ok(context)
    }

    pub async fn save(&self, item: &str, answer: Answer) -> Result<SavedAnswer, RunnerError> {
        let mut context = self.write(Access::Save, [(item, &answer)]).await?;
        let mut attempt = context.attempt().await?;
        let previous = attempt.answers.0.get(item).map(Answer::revision);
        let revision = attempt
            .answers
            .0
            .save(
                attempt.kind()?,
                &attempt.template_snapshot.0.questions,
                item,
                answer,
            )
            .map_err(|_| RunnerError::InvalidAnswer)?;
        let saved_at = if previous == Some(revision) {
            from_micros(attempt.answers_saved_at.ok_or(RunnerError::Invalid)?)
        } else {
            const SAVE: &str = "UPDATE assessment_submissions SET answers=$4, answers_saved_at=$5::text::timestamptz, updated_at=$5::text::timestamptz
                WHERE /*tenant*/organization_id=$1 AND business_unit_id=$2 AND id=$3 AND status='started'";
            sqlx::query(&tenant_sql(SAVE))
                .bind(context.tx.organization_id().as_uuid())
                .bind(context.unit.as_uuid())
                .bind(context.submission)
                .bind(attempt.answers)
                .bind(context.now.to_string())
                .execute(context.tx.conn())
                .await?;
            context.now
        };
        let response = SavedAnswer {
            saved_at: saved_at.to_string(),
            deadline_at: context.deadline.ok_or(RunnerError::Invalid)?.to_string(),
            server_now: context.now.to_string(),
            revision,
        };
        context.tx.commit().await?;
        Ok(response)
    }

    pub async fn submit(&self, answers: Option<Answers>) -> Result<RunnerState, RunnerError> {
        let answers = answers.unwrap_or_default();
        let mut context = self.write(Access::Submit, answers.entries()).await?;
        context
            .finish(Some(answers), Some(self.stage_entry))
            .await?;
        let state = context.state(self.origin).await?;
        context.tx.commit().await?;
        Ok(state)
    }
}

#[derive(sqlx::FromRow)]
struct Attempt {
    job_id: Uuid,
    kind: String,
    template_snapshot: Json<Content>,
    answers: Json<Answers>,
    answers_saved_at: Option<i64>,
    passing_score: Option<i16>,
}

impl Attempt {
    fn kind(&self) -> Result<TemplateKind, RunnerError> {
        TemplateKind::parse(&self.kind).ok_or(RunnerError::Invalid)
    }
}

impl AssessmentContext {
    async fn attempt(&mut self) -> Result<Attempt, RunnerError> {
        const ATTEMPT: &str = "SELECT job_id, kind, template_snapshot, answers, passing_score,
            (extract(epoch FROM answers_saved_at)*1000000)::bigint AS answers_saved_at
            FROM assessment_submissions WHERE /*tenant*/organization_id=$1 AND business_unit_id=$2 AND id=$3";
        Ok(sqlx::query_as(&tenant_sql(ATTEMPT))
            .bind(self.tx.organization_id().as_uuid())
            .bind(self.unit.as_uuid())
            .bind(self.submission)
            .fetch_one(self.tx.conn())
            .await?)
    }

    async fn progression(
        &mut self,
        attempt: &Attempt,
        score: Option<&super::scoring::Score>,
        stage_entry: Option<&dyn StageEntryDispatch>,
    ) -> Result<(Option<Progression>, Option<Uuid>), RunnerError> {
        let Some(score) = score.filter(|_| attempt.passing_score.is_some()) else {
            return Ok((None, None));
        };
        // The application and submission are already locked. Lock the job before
        // reading either position so a concurrent board edit cannot reorder them.
        const JOB: &str = "SELECT j.status, a.id, a.current_stage_id, a.revision, a.automations_held,
            s.invited_transition_id, s.advance_to_stage_id,
            (SELECT t.id FROM stage_transitions t
                WHERE t.organization_id=s.organization_id AND t.business_unit_id=s.business_unit_id
                  AND t.application_id=s.application_id ORDER BY t.moved_at DESC, t.id DESC LIMIT 1)
            FROM assessment_submissions s
            JOIN applications a ON a.organization_id=s.organization_id AND a.business_unit_id=s.business_unit_id AND a.id=s.application_id
            JOIN jobs j ON j.organization_id=s.organization_id AND j.business_unit_id=s.business_unit_id AND j.id=s.job_id
            WHERE /*tenant*/s.organization_id=$1 AND s.business_unit_id=$2 AND s.id=$3 FOR SHARE OF j";
        job_gate::share(self.tx.conn(), JobId::from_uuid(attempt.job_id)).await?;
        let (status, application, current, revision, held, invited, target, latest): (
            String,
            Uuid,
            Uuid,
            i64,
            bool,
            Uuid,
            Uuid,
            Uuid,
        ) = sqlx::query_as(&tenant_sql(JOB))
            .bind(self.tx.organization_id().as_uuid())
            .bind(self.unit.as_uuid())
            .bind(self.submission)
            .fetch_one(self.tx.conn())
            .await?;
        const TARGET: &str = "SELECT current_stage.position, target.position, target.category, target.archived_at IS NOT NULL
            FROM pipeline_stages target
            JOIN pipeline_stages current_stage ON current_stage.organization_id=target.organization_id
                AND current_stage.business_unit_id=target.business_unit_id AND current_stage.job_id=target.job_id
            WHERE /*tenant*/target.organization_id=$1 AND target.business_unit_id=$2
                AND target.id=$3 AND current_stage.id=$4 FOR SHARE OF target";
        let (current_position, target_position, category, archived): (
            String,
            String,
            String,
            bool,
        ) = sqlx::query_as(&tenant_sql(TARGET))
            .bind(self.tx.organization_id().as_uuid())
            .bind(self.unit.as_uuid())
            .bind(target)
            .bind(current)
            .fetch_one(self.tx.conn())
            .await?;
        let state = LockedPipeline {
            invited_transition: StageTransitionId::from_uuid(invited),
            latest_transition: StageTransitionId::from_uuid(latest),
            current_position: &current_position,
            target: PipelineStageId::from_uuid(target),
            target_position: &target_position,
            target_category: &category,
            target_archived: archived,
            job_status: crate::jobs::JobStatus::parse(&status).ok_or(RunnerError::Invalid)?,
            held,
        };
        let outcome = progression::decide(
            attempt.kind()?,
            attempt.passing_score.map(|n| n as u8),
            score,
            &state,
        );
        let Some(Progression::Advanced(to_stage)) = outcome else {
            return Ok((outcome, None));
        };
        let input = Move {
            job: None,
            to_stage,
            items: vec![MoveItem {
                application: ApplicationId::from_uuid(application),
                from_stage: PipelineStageId::from_uuid(current),
                expected_revision: revision,
            }],
            moved_by: MovePrincipal::Assessment(AssessmentSubmissionId::from_uuid(self.submission)),
            trace_id: None,
            at: self.now,
            candidate_message_provenance: None,
        };
        let stage_entry =
            stage_entry.ok_or_else(|| DbError::Query("stage entry producer missing".into()))?;
        match applications::move_stage(&mut self.tx, self.unit, input, stage_entry).await {
            Ok(moved) => Ok((outcome, Some(moved.transitions[0].as_uuid()))),
            Err(ApplicationError::Stale(_)) => Ok((Some(Progression::StageLeft), None)),
            Err(ApplicationError::ArchivedTarget | ApplicationError::WrongTarget) => {
                Ok((Some(Progression::TargetUnavailable), None))
            }
            Err(ApplicationError::Database(error)) => Err(error.into()),
            Err(error) => Err(DbError::Query(Box::new(error)).into()),
        }
    }

    async fn finish(
        &mut self,
        submitted: Option<Answers>,
        stage_entry: Option<&dyn StageEntryDispatch>,
    ) -> Result<(), RunnerError> {
        let mut attempt = self.attempt().await?;
        let kind = attempt.kind()?;
        let questions = &attempt.template_snapshot.0.questions;
        let explicit = submitted.is_some();
        let mut changed = false;
        for (item, answer) in submitted.unwrap_or_default().into_entries() {
            let previous = attempt.answers.0.get(&item).map(Answer::revision);
            let revision = attempt
                .answers
                .0
                .save(kind, questions, &item, answer)
                .map_err(|_| RunnerError::InvalidAnswer)?;
            changed |= previous != Some(revision);
        }
        let score = (kind != TemplateKind::Disc).then(|| {
            attempt
                .answers
                .0
                .score(questions, attempt.passing_score.map(|n| n as u8))
        });
        let vector = if kind == TemplateKind::Disc {
            attempt.answers.0.disc_vector()
        } else {
            None
        };
        let (progression, transition) = self
            .progression(&attempt, score.as_ref(), stage_entry)
            .await?;
        let (status, action, actor) = if explicit {
            (
                Status::Submitted,
                AssessmentAction::Submitted,
                Actor::Candidate(self.candidate),
            )
        } else {
            (Status::TimedOut, AssessmentAction::TimedOut, Actor::System)
        };
        const FINALIZE: &str = "UPDATE assessment_submissions SET status=$4, finalized_at=$5::text::timestamptz,
            updated_at=$5::text::timestamptz, answers=$6,
            answers_saved_at=CASE WHEN $7 THEN $5::text::timestamptz ELSE answers_saved_at END,
            earned_points=$8, total_points=$9, knockout_flagged=$10, passed=$11, progression=$12,
            disc_d=$13, disc_i=$14, disc_s=$15, disc_c=$16, progression_transition_id=$17,
            invitation_email=CASE WHEN invitation_email IN ('pending','sending') THEN 'failed' ELSE invitation_email END,
            claimed_until=NULL, claim_token=NULL, frozen_delivery=NULL
            WHERE /*tenant*/organization_id=$1 AND business_unit_id=$2 AND id=$3 AND status='started'";
        let result = sqlx::query(&tenant_sql(FINALIZE))
            .bind(self.tx.organization_id().as_uuid())
            .bind(self.unit.as_uuid())
            .bind(self.submission)
            .bind(if explicit { "submitted" } else { "timed_out" })
            .bind(self.now.to_string())
            .bind(attempt.answers)
            .bind(changed)
            .bind(score.as_ref().map(|s| s.earned_points))
            .bind(score.as_ref().map(|s| s.total_points))
            .bind(score.as_ref().map(|s| s.knockout_flagged))
            .bind(score.and_then(|s| s.passed))
            .bind(progression.map(Progression::as_str))
            .bind(vector.map(|v| v.d as i16))
            .bind(vector.map(|v| v.i as i16))
            .bind(vector.map(|v| v.s as i16))
            .bind(vector.map(|v| v.c as i16))
            .bind(transition)
            .execute(self.tx.conn())
            .await?;
        if result.rows_affected() != 1 {
            return Err(RunnerError::Finalized);
        }
        self.audit(action, actor).await?;
        self.status = status;
        Ok(())
    }
}

pub enum Due {
    Done,
    /// The queue validates the original cutoff and schedules the next attempt separately.
    Defer {
        cutoff: Timestamp,
        retry_at: Timestamp,
    },
}

pub async fn finalize_due(
    pool: &PgPool,
    job: AssessmentFinalization,
    lock_timeout: Duration,
    stage_entry: Option<&dyn StageEntryDispatch>,
) -> Result<Due, DbError> {
    let scope = TenantScope::new(OrganizationId::from_uuid(job.organization_id));
    let mut tx = begin(pool, &scope, lock_timeout)
        .await
        .map_err(worker_error)?;
    const LOOKUP: &str = "SELECT business_unit_id, (extract(epoch FROM deadline_at)*1000000)::bigint
        FROM assessment_submissions WHERE /*tenant*/organization_id=$1 AND id=$2 AND status='started'";
    let row: Option<(Uuid, i64)> = sqlx::query_as(&tenant_sql(LOOKUP))
        .bind(job.organization_id)
        .bind(job.submission_id)
        .fetch_optional(tx.conn())
        .await?;
    let Some((unit, deadline)) = row else {
        tx.commit().await?;
        return Ok(Due::Done);
    };
    let cutoff = Deadline::stored(from_micros(deadline)).cutoff();
    let now = database_now(&mut tx).await?;
    tx.commit().await?;
    if now <= cutoff {
        return Ok(defer(cutoff, now));
    }
    let result = AssessmentContext::locked(
        pool,
        scope,
        BusinessUnitId::from_uuid(unit),
        job.submission_id,
        None,
        lock_timeout,
        Access::Background,
    )
    .await;
    let mut context = match result {
        Ok(context) => context,
        Err(RunnerError::Invalid) => return Ok(Due::Done),
        Err(RunnerError::Busy | RunnerError::Database(DbError::LockTimeout)) => {
            return retry_after(pool, job, lock_timeout, cutoff).await;
        }
        Err(error) => return Err(worker_error(error)),
    };
    if context.status != Status::Started {
        context.tx.commit().await?;
        return Ok(Due::Done);
    }
    let deadline = Deadline::stored(
        context
            .deadline
            .ok_or_else(|| worker_error(RunnerError::Invalid))?,
    );
    if !deadline.is_late(context.now) {
        context.tx.commit().await?;
        return Ok(defer(deadline.cutoff(), context.now));
    }
    if let Err(error) = context.finish(None, stage_entry).await {
        context.tx.rollback().await?;
        if matches!(error, RunnerError::Database(DbError::LockTimeout)) {
            return retry_after(pool, job, lock_timeout, cutoff).await;
        }
        return Err(worker_error(error));
    }
    context.tx.commit().await?;
    Ok(Due::Done)
}

async fn retry_after(
    pool: &PgPool,
    job: AssessmentFinalization,
    timeout: Duration,
    cutoff: Timestamp,
) -> Result<Due, DbError> {
    let scope = TenantScope::new(OrganizationId::from_uuid(job.organization_id));
    let mut tx = begin(pool, &scope, timeout).await.map_err(worker_error)?;
    let now = database_now(&mut tx).await?;
    tx.commit().await?;
    Ok(defer(cutoff, now))
}

fn defer(cutoff: Timestamp, now: Timestamp) -> Due {
    Due::Defer {
        cutoff,
        retry_at: crate::ai::clock::add(cutoff.max(now), Duration::from_secs(1)),
    }
}

fn worker_error(error: RunnerError) -> DbError {
    match error {
        RunnerError::Database(error) => error,
        other => DbError::Query(Box::new(other)),
    }
}
