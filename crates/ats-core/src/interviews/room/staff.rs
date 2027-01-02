use super::revoke::Change;
use super::*;
use crate::{
    country_packs::NoticeLocale,
    extensions::interviewer::{AttemptHistory, AttemptSummary, Invitation},
    ids::{OrganizationId, UserId},
    interviews::transcripts::{self, Access, Metadata},
    privacy::audit::{Actor, AuditEvent},
};
use sqlx::Row;

pub struct Mail {
    pub template: &'static str,
    pub recipient: String,
    pub locale: NoticeLocale,
    pub organization: String,
    pub title: String,
    pub job: JobId,
    pub application: ApplicationId,
    pub interview: InterviewId,
    pub version: i32,
    pub expires_at: Timestamp,
    pub opt_out: bool,
}

async fn template(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    locale: NoticeLocale,
    opt_out: bool,
) -> Result<&'static str, Error> {
    let country = unit_country(tx, unit).await?;
    Ok(
        crate::country_packs::CountryPackRegistry::for_country(country)
            .interview_mail(locale, opt_out),
    )
}

pub(super) async fn unit_country(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
) -> Result<crate::country_packs::CountryCode, Error> {
    let unit = repo::business_units::get(tx, unit)
        .await?
        .ok_or(Error::NotFound)?;
    crate::country_packs::CountryCode::parse(&unit.country_code).ok_or(Error::Unavailable)
}

impl LockedRoom {
    pub async fn job_content(&mut self) -> Result<crate::jobs::JobContent, Error> {
        let job = self.job_id();
        Ok(repo::jobs::get(&mut self.tx, self.link.unit, job)
            .await?
            .ok_or(Error::NotFound)?
            .content)
    }

    async fn invitation_mail(&mut self) -> Result<Mail, Error> {
        let job = self.job_id();
        let recipient = self.candidate.email.clone().ok_or(Error::NoEmail)?;
        let title = self.job_content().await?.title;
        let organization = repo::organizations::current(&mut self.tx)
            .await?
            .ok_or(Error::Unavailable)?
            .name;
        let locale = NoticeLocale::parse(&self.state.locale).ok_or(Error::Unavailable)?;
        Ok(Mail {
            template: template(&mut self.tx, self.link.unit, locale, false).await?,
            recipient,
            locale,
            organization,
            title,
            job,
            application: self.link.application,
            interview: self.link.interview,
            version: self.link.version,
            expires_at: self.expires_at(),
            opt_out: false,
        })
    }
}

fn access(unit: BusinessUnitId, user: UserId) -> Access {
    Access {
        unit,
        user,
        read: true,
        manage: true,
    }
}

async fn metadata(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    user: UserId,
    id: InterviewId,
) -> Result<Metadata, Error> {
    transcripts::get(tx, access(unit, user), id)
        .await
        .map_err(|e| match e {
            transcripts::Error::NotFound => Error::NotFound,
            _ => Error::Unavailable,
        })
}

pub async fn invite(
    pool: &PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    user: UserId,
    application: ApplicationId,
    input: Invitation,
) -> Result<(Metadata, Mail), Error> {
    if !(3..=8).contains(&input.question_count) || !(1..=14).contains(&input.expires_in_days) {
        return Err(Error::StateConflict);
    }
    let mut tx = TenantTx::begin_read_committed(pool, &TenantScope::new(org)).await?;
    let candidate_id = repo::applications::candidate_of(&mut tx, unit, application.as_uuid())
        .await?
        .ok_or(Error::NotFound)?;
    let candidate = repo::candidates::get_for_update(&mut tx, unit, candidate_id)
        .await?
        .ok_or(Error::NotFound)?;
    if candidate.is_anonymized() {
        return Err(Error::Anonymized);
    }
    if repo::privacy_requests::erasure_scheduled(&mut tx, unit, candidate_id).await? {
        return Err(Error::StateConflict);
    }
    let recipient = candidate.email.ok_or(Error::NoEmail)?;
    let app = repo::applications::lock_for_interview(&mut tx, unit, application.as_uuid())
        .await?
        .filter(|a| a.candidate_id == candidate_id.as_uuid())
        .ok_or(Error::NotFound)?;
    let job = JobId::from_uuid(app.job_id);
    repo::pipeline::get_stage(&mut tx, unit, job, input.stage_id)
        .await?
        .filter(|s| s.archived_at.is_none())
        .ok_or(Error::NotFound)?;
    let locale = match input.locale {
        Some(value) => NoticeLocale::parse(&value).ok_or(Error::StateConflict)?,
        None => candidate.locale,
    };
    let now = database_now(&mut tx).await?;
    let id = InterviewId::new();
    let expires_at = now
        .checked_add(std::time::Duration::from_secs(
            u64::from(input.expires_in_days) * 86400,
        ))
        .map_err(|_| Error::Unavailable)?;
    let existing: Option<Uuid> = sqlx::query_scalar(&tenant_sql(concat!(
        privacy::before_withdrawal!(
            "SELECT i.id FROM interviews i WHERE /*tenant*/i.organization_id = $1
             AND i.business_unit_id = $2 AND i.application_id = $3 AND i.kind = 'ai_autonomous_voice'
             AND i.status IN ('invited','in_progress')"
        ),
        " ORDER BY i.id LIMIT 1 FOR UPDATE OF i"
    )))
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(application.as_uuid())
    .fetch_optional(tx.conn())
    .await?;
    if let Some(existing) = existing {
        return Err(Error::AlreadyOpen(InterviewId::from_uuid(existing)));
    }
    sqlx::query(
        "INSERT INTO interviews (organization_id,business_unit_id,id,job_id,application_id,candidate_id,
          stage_id,kind,status,locale,created_by,question_count,created_at,expires_at)
        VALUES ($1,$2,$3,$4,$5,$6,$7,'ai_autonomous_voice','invited',$8,$9,$10,$11::text::timestamptz,$12::text::timestamptz
        )").bind(org.as_uuid()).bind(unit.as_uuid()).bind(id.as_uuid()).bind(app.job_id)
        .bind(application.as_uuid()).bind(candidate_id.as_uuid()).bind(input.stage_id)
        .bind(locale.as_str()).bind(user.as_uuid()).bind(i16::from(input.question_count))
        .bind(now.to_string()).bind(expires_at.to_string()).execute(tx.conn()).await?;
    repo::audit_logs::append(
        &mut tx,
        &crate::privacy::audit::NewAuditEntry {
            business_unit_id: Some(unit),
            actor: Actor::User(user),
            subject: crate::privacy::audit::Subject::Candidate(candidate_id),
            event: AuditEvent::InterviewInvited { interview_id: id },
            trace_id: None,
            occurred_at: now,
        },
    )
    .await?;
    let organization = repo::organizations::current(&mut tx)
        .await?
        .ok_or(Error::Unavailable)?
        .name;
    let title = repo::jobs::get(&mut tx, unit, job)
        .await?
        .ok_or(Error::NotFound)?
        .content
        .title;
    let meta = metadata(&mut tx, unit, user, id).await?;
    let template = template(&mut tx, unit, locale, false).await?;
    tx.commit().await?;
    Ok((
        meta,
        Mail {
            template,
            recipient,
            locale,
            organization,
            title,
            job,
            application,
            interview: id,
            version: 1,
            expires_at,
            opt_out: false,
        },
    ))
}

pub(super) async fn locate(
    pool: &PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    id: InterviewId,
) -> Result<RoomLink, Error> {
    let mut tx = TenantTx::begin_read_committed(pool, &TenantScope::new(org)).await?;
    let (candidate, application, version): (Uuid, Uuid, i32) = sqlx::query_as(&tenant_sql(
        "SELECT candidate_id,application_id,link_version FROM interviews
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
         AND kind = 'ai_autonomous_voice' AND status <> 'purged'",
    ))
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(id.as_uuid())
    .fetch_optional(tx.conn())
    .await?
    .ok_or(Error::NotFound)?;
    tx.commit().await?;
    Ok(RoomLink {
        org,
        unit,
        candidate: CandidateId::from_uuid(candidate),
        application: ApplicationId::from_uuid(application),
        interview: id,
        version,
    })
}

pub async fn manage(
    pool: &PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    user: UserId,
    id: InterviewId,
    resend: bool,
) -> Result<(Metadata, Option<Mail>), Error> {
    let link = locate(pool, org, unit, id).await?;
    let mut room = link
        .lock_with(pool, None, true)
        .await
        .map_err(|e| match e {
            Error::InvalidToken => Error::StateConflict,
            e => e,
        })?;
    let change = if resend {
        Change::Resend
    } else {
        Change::Cancel
    };
    room.change(change, Actor::User(user)).await?;
    let mail = if resend {
        Some(room.invitation_mail().await?)
    } else {
        None
    };
    let meta = metadata(&mut room.tx, unit, user, id).await?;
    room.commit().await?;
    Ok((meta, mail))
}

pub async fn history(
    pool: &PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    user: UserId,
    id: InterviewId,
) -> Result<AttemptHistory, Error> {
    let mut tx = TenantTx::begin_read_committed(pool, &TenantScope::new(org)).await?;
    let meta = metadata(&mut tx, unit, user, id).await?;
    if meta.kind.0 != super::super::InterviewKind::AiAutonomousVoice {
        return Err(Error::NotFound);
    }
    let rows = sqlx::query(&tenant_sql(
        "SELECT id,to_jsonb(mode) AS mode,number,to_jsonb(status) AS status,
            to_jsonb(started_at) #>> '{}' AS started_at,to_jsonb(deadline_at) #>> '{}' AS deadline_at,
            to_jsonb(ended_at) #>> '{}' AS ended_at FROM interview_attempts
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND interview_id = $3 ORDER BY started_at,id"))
        .bind(org.as_uuid()).bind(unit.as_uuid()).bind(id.as_uuid()).fetch_all(tx.conn()).await?;
    let items = rows
        .iter()
        .map(|row| {
            Ok(AttemptSummary {
                id: row.try_get("id")?,
                mode: row.try_get::<Json<_>, _>("mode")?.0,
                number: row.try_get::<i16, _>("number")? as u16,
                status: row.try_get::<Json<_>, _>("status")?.0,
                started_at: row.try_get("started_at")?,
                deadline_at: row.try_get("deadline_at")?,
                ended_at: row.try_get("ended_at")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()?;
    tx.commit().await?;
    Ok(AttemptHistory { items })
}

impl OptOutNotice {
    /// Resolve the inviter only at delivery. A missing or purged interview has no notice.
    /// The lease fences retries after a crash. The provider key stays stable across retries.
    pub async fn deliver<F, Fut>(self, pool: &PgPool, send: F) -> Result<(), Error>
    where
        F: FnOnce(Mail) -> Fut,
        Fut: std::future::Future<Output = Result<(), Error>>,
    {
        let scope = TenantScope::new(OrganizationId::from_uuid(self.organization_id));
        let unit = BusinessUnitId::from_uuid(self.business_unit_id);
        let mut tx = TenantTx::begin_read_committed(pool, &scope).await?;
        let row = sqlx::query(&tenant_sql(
            "SELECT created_by, job_id, application_id, locale, link_version,
              (extract(epoch FROM expires_at) * 1000000)::bigint AS expiry,
              opt_out_notice_lease_until > clock_timestamp() AS busy
             FROM interviews WHERE /*tenant*/organization_id = $1
               AND business_unit_id = $2 AND id = $3 AND status = 'opted_out'
               AND kind = 'ai_autonomous_voice' AND opt_out_notice_sent_at IS NULL FOR UPDATE",
        ))
        .bind(self.organization_id)
        .bind(self.business_unit_id)
        .bind(self.interview_id)
        .fetch_optional(tx.conn())
        .await?;
        let Some(row) = row else {
            tx.commit().await?;
            return Ok(());
        };
        if row.try_get::<Option<bool>, _>("busy")? == Some(true) {
            return Err(Error::Unavailable);
        }
        let recipient = repo::users::get(&mut tx, UserId::from_uuid(row.try_get("created_by")?))
            .await?
            .ok_or(Error::Unavailable)?
            .email;
        let job = JobId::from_uuid(row.try_get("job_id")?);
        let title = repo::jobs::get(&mut tx, unit, job)
            .await?
            .ok_or(Error::Unavailable)?
            .content
            .title;
        let organization = repo::organizations::current(&mut tx)
            .await?
            .ok_or(Error::Unavailable)?
            .name;
        let locale = NoticeLocale::parse(row.try_get("locale")?).ok_or(Error::Unavailable)?;
        let mail = Mail {
            template: template(&mut tx, unit, locale, true).await?,
            recipient,
            locale,
            organization,
            title,
            job,
            application: ApplicationId::from_uuid(row.try_get("application_id")?),
            interview: InterviewId::from_uuid(self.interview_id),
            version: row.try_get("link_version")?,
            expires_at: Timestamp::from_microsecond(row.try_get("expiry")?)
                .map_err(|_| Error::Unavailable)?,
            opt_out: true,
        };
        let lease: i64 = sqlx::query_scalar(&tenant_sql(
            "UPDATE interviews SET opt_out_notice_lease_until = clock_timestamp() + interval '2 minutes'
             WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
             RETURNING (extract(epoch FROM opt_out_notice_lease_until) * 1000000)::bigint",
        )).bind(self.organization_id).bind(self.business_unit_id).bind(self.interview_id)
        .fetch_one(tx.conn()).await?;
        tx.commit().await?;

        let result = send(mail).await;
        let mut tx = TenantTx::begin_read_committed(pool, &scope).await?;
        let changed = sqlx::query(&tenant_sql(
            "UPDATE interviews SET opt_out_notice_lease_until = NULL,
              opt_out_notice_sent_at = CASE WHEN $5 THEN clock_timestamp() END
             WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
               AND (extract(epoch FROM opt_out_notice_lease_until) * 1000000)::bigint = $4",
        ))
        .bind(self.organization_id)
        .bind(self.business_unit_id)
        .bind(self.interview_id)
        .bind(lease)
        .bind(result.is_ok())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        if changed.rows_affected() != 1 {
            return Err(Error::Unavailable);
        }
        result
    }
}
