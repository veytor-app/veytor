//! All reads and writes use the caller's organization and business unit.
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sqlx::{Row, postgres::PgRow, types::Json};

use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, JobId, JobProspectId, OutreachSequenceId};
use crate::outreach::{LawfulBasis, ProspectStatus, SequenceStatus, Step};
use crate::repo::{candidates::CreatedBy, from_micros, micros, tenant_sql};
use crate::tenancy::TenantTx;

/// The caller holds the candidate lock. Only a successful transition cancels messages.
pub async fn cancel_enrollment(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: crate::ids::OutreachEnrollmentId,
    at: Timestamp,
) -> Result<bool, DbError> {
    let changed = sqlx::query_scalar::<_, bool>(&tenant_sql(
        "WITH ended AS (
            UPDATE outreach_enrollments SET status = 'completed', end_reason = 'cancelled',
                ended_at = to_timestamp($4::float8 / 1000000)
            WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
              AND status = 'active'
            RETURNING id
        ), cancelled AS (
            UPDATE outreach_messages SET status = 'cancelled', outcome_code = 'cancelled_by_staff',
                updated_at = to_timestamp($4::float8 / 1000000)
            WHERE organization_id = $1 AND business_unit_id = $2 AND enrollment_id IN (SELECT id FROM ended)
              AND status = 'scheduled'
        )
        SELECT EXISTS (SELECT 1 FROM ended)",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(unit.as_uuid())
    .bind(id.as_uuid())
    .bind(micros(at))
    .fetch_one(tx.conn())
    .await?;
    Ok(changed)
}

/// Read one enrollment or a candidate's history in one snapshot. Only the comparison
/// of the reply sender with the destination can leave the repository.
pub async fn enrollments(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: Option<CandidateId>,
    enrollment: Option<crate::ids::OutreachEnrollmentId>,
) -> Result<Vec<crate::outreach::OutreachEnrollment>, DbError> {
    let rows = sqlx::query_scalar::<_, Json<crate::outreach::OutreachEnrollment>>(&tenant_sql(
        "SELECT jsonb_build_object(
            'id', e.id, 'candidate_id', e.candidate_id, 'prospect_id', e.prospect_id,
            'job_id', e.job_id, 'sequence', jsonb_build_object('id', s.id, 'name', s.name),
            'status', e.status, 'end_reason', e.end_reason, 'reply_channel', e.reply_channel,
            'replied_at', e.replied_at, 'recipient_timezone', e.recipient_timezone,
            'recipient_country', e.recipient_country,
            'sender', jsonb_build_object('user_id', u.id, 'display_name', u.display_name),
            'enrolled_at', e.enrolled_at, 'ended_at', e.ended_at,
            'timeline', COALESCE((
                SELECT jsonb_agg(jsonb_build_object(
                    'id', m.id, 'direction', m.direction, 'channel', m.channel,
                    'step_index', m.step_index, 'status', m.status, 'outcome_code', m.outcome_code,
                    'earliest_at', m.earliest_at, 'send_at', m.send_at, 'sent_at', m.sent_at,
                    'received_at', m.received_at, 'subject', m.subject, 'body', m.body,
                    'facts_used', m.facts_used,
                    'sender_differs', COALESCE(m.reply_sender_hash <> e.email_hash, false)
                ) ORDER BY m.created_at, m.id)
                FROM outreach_messages m
                WHERE m.organization_id = e.organization_id AND m.business_unit_id = e.business_unit_id
                  AND m.candidate_id = e.candidate_id AND m.enrollment_id = e.id
            ), '[]'::jsonb))
         FROM outreach_enrollments e
         JOIN outreach_sequences s ON s.organization_id = e.organization_id
             AND s.business_unit_id = e.business_unit_id AND s.id = e.sequence_id
         JOIN users u ON u.organization_id = e.organization_id AND u.id = e.sender_user_id
         WHERE /*tenant*/e.organization_id = $1 AND e.business_unit_id = $2
           AND ($3::uuid IS NULL OR e.candidate_id = $3)
           AND ($4::uuid IS NULL OR e.id = $4)
         ORDER BY e.enrolled_at DESC, e.id DESC",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(unit.as_uuid())
    .bind(candidate.map(CandidateId::as_uuid))
    .bind(enrollment.map(crate::ids::OutreachEnrollmentId::as_uuid))
    .fetch_all(tx.conn())
    .await?;
    Ok(rows.into_iter().map(|row| row.0).collect())
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Facts {
    pub headline: Option<String>,
    pub current_title: Option<String>,
    pub current_company: Option<String>,
    #[serde(default)]
    pub skills: Vec<String>,
    pub profile_url: Option<String>,
    pub timezone: Option<String>,
    pub source_label: Option<String>,
}

pub struct Profile {
    pub facts: Facts,
    pub basis: Option<LawfulBasis>,
    pub due_at: Option<Timestamp>,
    pub given_at: Option<Timestamp>,
    pub via: Option<String>,
    pub version: Option<i32>,
    pub message_id: Option<uuid::Uuid>,
    pub address_kind: Option<String>,
    pub address_hash: Option<String>,
}

pub async fn profile(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<Option<Profile>, DbError> {
    let row = sqlx::query(&tenant_sql(
        "SELECT headline, current_title, current_company, skills, profile_url, timezone, source_label,
                lawful_basis, (extract(epoch FROM privacy_notice_due_at) * 1000000)::bigint AS due_at,
                (extract(epoch FROM privacy_notice_given_at) * 1000000)::bigint AS given_at, privacy_notice_via,
                privacy_notice_version, privacy_notice_message_id, privacy_notice_address_kind,
                encode(privacy_notice_address_hash, 'hex') AS privacy_notice_address_hash
         FROM candidate_sourcing_profiles
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3"))
        .bind(tx.organization_id().as_uuid()).bind(unit.as_uuid()).bind(candidate.as_uuid())
        .fetch_optional(tx.conn()).await?;
    row.map(|row| {
        Ok(Profile {
            facts: Facts {
                headline: row.try_get("headline")?,
                current_title: row.try_get("current_title")?,
                current_company: row.try_get("current_company")?,
                skills: row.try_get("skills")?,
                profile_url: row.try_get("profile_url")?,
                timezone: row.try_get("timezone")?,
                source_label: row.try_get("source_label")?,
            },
            basis: row
                .try_get::<Option<Json<LawfulBasis>>, _>("lawful_basis")?
                .map(|v| v.0),
            due_at: row.try_get::<Option<i64>, _>("due_at")?.map(from_micros),
            given_at: row.try_get::<Option<i64>, _>("given_at")?.map(from_micros),
            via: row.try_get("privacy_notice_via")?,
            version: row.try_get("privacy_notice_version")?,
            message_id: row.try_get("privacy_notice_message_id")?,
            address_kind: row.try_get("privacy_notice_address_kind")?,
            address_hash: row.try_get("privacy_notice_address_hash")?,
        })
    })
    .transpose()
}

/// The caller holds the candidate lock. A later import can replace the basis, never the deadline.
pub struct ProfileWrite<'a> {
    pub facts: &'a Facts,
    pub basis: Option<&'a LawfulBasis>,
    pub due_at: Option<Timestamp>,
    pub by: CreatedBy,
    pub at: Timestamp,
}

pub async fn save_profile(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    write: ProfileWrite<'_>,
) -> Result<(), DbError> {
    let facts = write.facts;
    let result = sqlx::query(&tenant_sql(
        "INSERT INTO candidate_sourcing_profiles
             (organization_id, business_unit_id, candidate_id, headline, current_title,
              current_company, skills, profile_url, timezone, source_label, lawful_basis,
              privacy_notice_due_at, updated_by, created_at, updated_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, to_timestamp($12::float8 / 1000000),
                 $13::jsonb, to_timestamp($14::float8 / 1000000), to_timestamp($14::float8 / 1000000))
         ON CONFLICT (candidate_id) DO UPDATE SET
             headline = excluded.headline, current_title = excluded.current_title,
             current_company = excluded.current_company, skills = excluded.skills,
             profile_url = excluded.profile_url, timezone = excluded.timezone,
             source_label = excluded.source_label, updated_by = excluded.updated_by,
             lawful_basis = coalesce(excluded.lawful_basis, candidate_sourcing_profiles.lawful_basis),
             updated_at = excluded.updated_at
         WHERE /*tenant*/candidate_sourcing_profiles.organization_id = $1
           AND candidate_sourcing_profiles.business_unit_id = $2"))
        .bind(tx.organization_id().as_uuid()).bind(unit.as_uuid()).bind(candidate.as_uuid())
        .bind(&facts.headline).bind(&facts.current_title).bind(&facts.current_company)
        .bind(&facts.skills).bind(&facts.profile_url).bind(&facts.timezone).bind(&facts.source_label)
        .bind(write.basis.map(Json)).bind(write.due_at.map(micros)).bind(write.by.to_json()).bind(micros(write.at))
        .execute(tx.conn()).await?;
    if result.rows_affected() != 1 {
        return Err(sqlx::Error::RowNotFound.into());
    }
    Ok(())
}

pub struct Prospect {
    pub id: JobProspectId,
    pub job: JobId,
    pub candidate: CandidateId,
    pub status: ProspectStatus,
    pub application: Option<uuid::Uuid>,
    pub created_at: Timestamp,
}

fn read_prospect(row: PgRow) -> Result<Prospect, DbError> {
    Ok(Prospect {
        id: JobProspectId::from_uuid(row.try_get("id")?),
        job: JobId::from_uuid(row.try_get("job_id")?),
        candidate: CandidateId::from_uuid(row.try_get("candidate_id")?),
        status: serde_json::from_value(row.try_get("status")?)
            .map_err(|e| DbError::Query(Box::new(e)))?,
        application: row.try_get("application_id")?,
        created_at: from_micros(row.try_get("created_at")?),
    })
}

pub async fn prospect(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: JobProspectId,
) -> Result<Option<Prospect>, DbError> {
    sqlx::query(&tenant_sql(
        "SELECT id, job_id, candidate_id, to_jsonb(status) AS status, application_id, (extract(epoch FROM created_at) * 1000000)::bigint AS created_at
         FROM job_prospects WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3"))
        .bind(tx.organization_id().as_uuid()).bind(unit.as_uuid()).bind(id.as_uuid())
        .fetch_optional(tx.conn()).await?.map(read_prospect).transpose()
}

pub async fn add(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    candidate: CandidateId,
    by: CreatedBy,
    at: Timestamp,
) -> Result<(Prospect, bool), DbError> {
    let row = sqlx::query(
        "INSERT INTO job_prospects
            (organization_id, business_unit_id, job_id, candidate_id, id, status, created_by, created_at, updated_at)
         VALUES ($1, $2, $3, $4, $5, 'sourced', $6::jsonb, to_timestamp($7::float8 / 1000000), to_timestamp($7::float8 / 1000000))
         ON CONFLICT (job_id, candidate_id) DO NOTHING
         RETURNING id, job_id, candidate_id, to_jsonb(status) AS status, application_id, (extract(epoch FROM created_at) * 1000000)::bigint AS created_at")
        .bind(tx.organization_id().as_uuid()).bind(unit.as_uuid()).bind(job.as_uuid()).bind(candidate.as_uuid())
        .bind(JobProspectId::new().as_uuid()).bind(by.to_json()).bind(micros(at))
        .fetch_optional(tx.conn()).await?;
    if let Some(row) = row {
        return Ok((read_prospect(row)?, true));
    }
    let row = sqlx::query(&tenant_sql(
        "SELECT id, job_id, candidate_id, to_jsonb(status) AS status, application_id, (extract(epoch FROM created_at) * 1000000)::bigint AS created_at
         FROM job_prospects WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3 AND candidate_id = $4"))
        .bind(tx.organization_id().as_uuid()).bind(unit.as_uuid()).bind(job.as_uuid()).bind(candidate.as_uuid())
        .fetch_one(tx.conn()).await?;
    Ok((read_prospect(row)?, false))
}

pub async fn list(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    status: Option<ProspectStatus>,
    cursor: Option<(Timestamp, JobProspectId)>,
) -> Result<Vec<Prospect>, DbError> {
    sqlx::query(&tenant_sql(
        "SELECT id, job_id, candidate_id, to_jsonb(status) AS status, application_id, (extract(epoch FROM created_at) * 1000000)::bigint AS created_at
         FROM job_prospects WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
           AND ($4::text IS NULL OR status = $4)
           AND ($5::bigint IS NULL OR (created_at, id) < (to_timestamp($5::float8 / 1000000), $6))
         ORDER BY created_at DESC, id DESC LIMIT 51"))
        .bind(tx.organization_id().as_uuid()).bind(unit.as_uuid()).bind(job.as_uuid())
        .bind(status.map(ProspectStatus::as_str)).bind(cursor.map(|c| micros(c.0))).bind(cursor.map(|c| c.1.as_uuid()))
        .fetch_all(tx.conn()).await?.into_iter().map(read_prospect).collect()
}

pub async fn dismiss(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: JobProspectId,
    at: Timestamp,
) -> Result<bool, DbError> {
    Ok(sqlx::query(&tenant_sql(
        "UPDATE job_prospects SET status = 'dismissed', updated_at = to_timestamp($4::float8 / 1000000)
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 AND status = 'sourced'
           AND NOT EXISTS (
               SELECT 1 FROM outreach_enrollments
               WHERE organization_id = $1 AND business_unit_id = $2
                 AND prospect_id = $3 AND status = 'active'
           )"))
        .bind(tx.organization_id().as_uuid()).bind(unit.as_uuid()).bind(id.as_uuid()).bind(micros(at))
        .execute(tx.conn()).await?.rows_affected() == 1)
}

pub struct Sequence {
    pub id: OutreachSequenceId,
    pub job: JobId,
    pub name: String,
    pub locale: String,
    pub steps: Vec<Step>,
    pub findings: Vec<serde_json::Value>,
    pub status: SequenceStatus,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

fn read_sequence(row: PgRow) -> Result<Sequence, DbError> {
    Ok(Sequence {
        id: OutreachSequenceId::from_uuid(row.try_get("id")?),
        job: JobId::from_uuid(row.try_get("job_id")?),
        name: row.try_get("name")?,
        locale: row.try_get("locale")?,
        steps: row.try_get::<Json<Vec<Step>>, _>("steps")?.0,
        findings: row
            .try_get::<Json<Vec<serde_json::Value>>, _>("findings")?
            .0,
        status: serde_json::from_value(row.try_get("status")?)
            .map_err(|e| DbError::Query(Box::new(e)))?,
        created_at: from_micros(row.try_get("created_at")?),
        updated_at: from_micros(row.try_get("updated_at")?),
    })
}

pub async fn sequence(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: OutreachSequenceId,
    lock: bool,
) -> Result<Option<Sequence>, DbError> {
    let sql = if lock {
        "SELECT id, job_id, name, locale, steps, findings, to_jsonb(status) AS status, (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
                (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at
         FROM outreach_sequences WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 FOR UPDATE"
    } else {
        "SELECT id, job_id, name, locale, steps, findings, to_jsonb(status) AS status, (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
                (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at
         FROM outreach_sequences WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3"
    };
    sqlx::query(&tenant_sql(sql))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?
        .map(read_sequence)
        .transpose()
}

pub async fn sequences(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
) -> Result<Vec<Sequence>, DbError> {
    sqlx::query(&tenant_sql(
        "SELECT id, job_id, name, locale, steps, findings, to_jsonb(status) AS status, (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
                (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at
         FROM outreach_sequences WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
         ORDER BY created_at DESC, id DESC"))
        .bind(tx.organization_id().as_uuid()).bind(unit.as_uuid()).bind(job.as_uuid())
        .fetch_all(tx.conn()).await?.into_iter().map(read_sequence).collect()
}

pub async fn create_sequence(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    sequence: &Sequence,
    by: CreatedBy,
) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO outreach_sequences (organization_id, business_unit_id, job_id, id, name, locale, steps, findings, status, created_by, created_at, updated_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'draft', $9::jsonb, to_timestamp($10::float8 / 1000000), to_timestamp($10::float8 / 1000000))")
        .bind(tx.organization_id().as_uuid()).bind(unit.as_uuid()).bind(sequence.job.as_uuid()).bind(sequence.id.as_uuid())
        .bind(&sequence.name).bind(&sequence.locale).bind(Json(&sequence.steps)).bind(Json(&sequence.findings)).bind(by.to_json()).bind(micros(sequence.created_at))
        .execute(tx.conn()).await?;
    Ok(())
}

pub async fn save_sequence(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    sequence: &Sequence,
) -> Result<(), DbError> {
    let result = sqlx::query(&tenant_sql(
        "UPDATE outreach_sequences SET name = $4, locale = $5, steps = $6, findings = $7, status = $8,
                updated_at = to_timestamp($9::float8 / 1000000)
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 AND status <> 'archived'"))
        .bind(tx.organization_id().as_uuid()).bind(unit.as_uuid()).bind(sequence.id.as_uuid())
        .bind(&sequence.name).bind(&sequence.locale).bind(Json(&sequence.steps)).bind(Json(&sequence.findings)).bind(sequence.status.as_str()).bind(micros(sequence.updated_at))
        .execute(tx.conn()).await?;
    if result.rows_affected() != 1 {
        return Err(sqlx::Error::RowNotFound.into());
    }
    Ok(())
}

pub async fn export(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: CandidateId,
) -> Result<serde_json::Value, DbError> {
    let profile = profile(tx, unit, id).await?;
    let prospects = sqlx::query_scalar::<_, serde_json::Value>(&tenant_sql(
        "SELECT jsonb_build_object('job_id', p.job_id, 'job_title', j.title,
                                   'status', p.status, 'created_at', p.created_at)
         FROM job_prospects p
         JOIN jobs j ON (j.organization_id, j.business_unit_id, j.id) =
                        (p.organization_id, p.business_unit_id, p.job_id)
         WHERE /*tenant*/p.organization_id = $1 AND p.business_unit_id = $2 AND p.candidate_id = $3
         ORDER BY p.created_at, p.id",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(unit.as_uuid())
    .bind(id.as_uuid())
    .fetch_all(tx.conn())
    .await?;
    Ok(serde_json::json!({
        "sourcing_profile": profile.as_ref().map(|p| &p.facts),
        "lawful_basis": profile.as_ref().and_then(|p| p.basis.as_ref()),
        "privacy_notice_due_at": profile.as_ref().and_then(|p| p.due_at).map(|t| t.to_string()),
        "privacy_notice_given_at": profile.as_ref().and_then(|p| p.given_at).map(|t| t.to_string()),
        "privacy_notice_via": profile.as_ref().and_then(|p| p.via.as_ref()),
        "privacy_notice_version": profile.as_ref().and_then(|p| p.version),
        "prospects": prospects,
    }))
}

pub async fn erase(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: CandidateId,
) -> Result<(), DbError> {
    // Keep prospects for job counts. The candidate is anonymized in place.
    sqlx::query(&tenant_sql(
        "DELETE FROM candidate_sourcing_profiles WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(unit.as_uuid())
    .bind(id.as_uuid())
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Serialize the quota check with the audit append for this principal. A rolled-back
/// import does not consume a slot. The oldest of the last 600 bounds the retry.
pub async fn import_retry_after(
    tx: &mut TenantTx,
    by: CreatedBy,
    at: Timestamp,
) -> Result<Option<std::time::Duration>, DbError> {
    let org = tx.organization_id().as_uuid();
    let actor = by.actor().to_json();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('outreach.import:' || $1::text || ':' || $2::text, 0))")
        .bind(org).bind(&actor).execute(tx.conn()).await?;
    let oldest = sqlx::query_scalar::<_, i64>(&tenant_sql(
        "SELECT (extract(epoch FROM occurred_at) * 1000000)::bigint FROM audit_logs
         WHERE /*tenant*/organization_id = $1 AND action = 'outreach.profile_imported'
           AND actor = $2 AND occurred_at > to_timestamp($3::float8 / 1000000)
         ORDER BY occurred_at DESC LIMIT 1 OFFSET 599",
    ))
    .bind(org)
    .bind(actor)
    .bind(micros(at) - 3_600_000_000)
    .fetch_optional(tx.conn())
    .await?;
    Ok(oldest.map(|start| {
        let elapsed = micros(at).saturating_sub(start).max(0);
        std::time::Duration::from_secs(
            ((3_600_000_000 - elapsed).max(1) as u64).div_ceil(1_000_000),
        )
    }))
}

/// Lock the current addresses together after candidate locks and before enrollment locks.
pub async fn lock_addresses(
    tx: &mut TenantTx,
    key: &crate::messaging::hash_key::HashKey,
    email: Option<&str>,
    phone: Option<&str>,
) -> Result<(), DbError> {
    use crate::messaging::ChannelKind;
    let organization = tx.organization_id();
    let mut digests = Vec::with_capacity(3);
    if let Some(email) = email {
        digests.push(key.address_digest(organization, ChannelKind::Email, email));
    }
    if let Some(phone) = phone {
        for channel in [ChannelKind::Whatsapp, ChannelKind::Sms] {
            digests.push(key.address_digest(organization, channel, phone));
        }
    }
    super::messaging_sessions::lock_addresses(tx, &digests).await
}
