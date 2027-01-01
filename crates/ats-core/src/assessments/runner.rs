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
use crate::ids::{BusinessUnitId, CandidateId, OrganizationId};
use crate::repo::{self, from_micros, record_query, tenant_sql};
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

use super::credential::{AssessmentLinkKey, VerifiedCredential};
use super::deadline::Status;
use super::runner_items::{self, RunnerItem};
use super::scoring::Answers;
use super::templates::{Content, DISC_INSTRUMENT, TemplateKind};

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

#[derive(Serialize, ToSchema)]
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

struct AssessmentContext {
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
    ) -> Result<Self, RunnerError> {
        let (scope, unit) = lookup_runner_scope(pool, credential).await?;
        let mut tx = TenantTx::begin_guarded(pool, &scope, lock_timeout).await?;
        let submission = credential.submission_id();
        const CANDIDATE: &str = "SELECT candidate_id FROM assessment_submissions
            WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";
        let candidate: Uuid = sqlx::query_scalar(&tenant_sql(CANDIDATE))
            .bind(scope.organization_id().as_uuid())
            .bind(unit.as_uuid())
            .bind(submission)
            .fetch_optional(tx.conn())
            .await?
            .ok_or(RunnerError::Invalid)?;
        let candidate =
            repo::candidates::get_for_share(&mut tx, unit, CandidateId::from_uuid(candidate))
                .await?
                .filter(|row| !row.is_anonymized())
                .ok_or(RunnerError::Invalid)?;
        const BINDING: &str = "SELECT status, link_version, recipient_email_sha256,
            (extract(epoch FROM expires_at) * 1000000)::bigint AS expires_at,
            (extract(epoch FROM finalized_at) * 1000000)::bigint AS finalized_at,
            (extract(epoch FROM deadline_at) * 1000000)::bigint AS deadline_at
            FROM assessment_submissions
            WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
                AND candidate_id = $4 AND signing_generation = 1
            FOR SHARE";
        let binding: Binding = sqlx::query_as(&tenant_sql(BINDING))
            .bind(scope.organization_id().as_uuid())
            .bind(unit.as_uuid())
            .bind(submission)
            .bind(candidate.id.as_uuid())
            .fetch_optional(tx.conn())
            .await?
            .ok_or(RunnerError::Invalid)?;
        let now = repo::messaging_sessions::database_now(&mut tx).await?;
        let status = Status::from_db(&binding.status).ok_or(RunnerError::Invalid)?;
        if credential.link_version() != binding.link_version
            || !status.accepts(
                now,
                from_micros(binding.expires_at),
                binding.finalized_at.map(from_micros),
            )
            || binding.recipient_email_sha256.is_some_and(|bound| {
                candidate.email.as_deref().map(recipient_digest).as_ref() != Some(&bound)
            })
        {
            return Err(RunnerError::Invalid);
        }
        Ok(Self {
            tx,
            unit,
            submission,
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
) -> Result<AssessmentContext, RunnerError> {
    let result = match key.verify(token) {
        Some(credential) => AssessmentContext::read(pool, &credential, lock_timeout).await,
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
    let mut context = authenticate(pool, key, token, ip, lock_timeout).await?;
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
    let mut context = authenticate(pool, key, token, ip, lock_timeout).await?;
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
