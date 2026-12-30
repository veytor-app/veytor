//! All reads and writes use the caller's organization and business unit.
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sqlx::{Row, postgres::PgRow, types::Json};

use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, JobId, JobProspectId, OutreachSequenceId};
use crate::outreach::{
    EndReason, EnrollmentStatus, LawfulBasis, MessageStatus, OutcomeCode, ProspectStatus,
    SequenceStatus, Step,
};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::repo::{candidates::CreatedBy, from_micros, micros, tenant_sql};
use crate::tenancy::TenantTx;

pub struct AddressStop {
    pub kind: crate::candidates::identity::ProofKind,
    pub unit: Option<BusinessUnitId>,
    pub at: Timestamp,
}

pub struct OptOuts {
    pub candidate: Option<Timestamp>,
    pub addresses: Vec<AddressStop>,
}

/// Read after the candidate and shared address locks. The caller decides which reasons
/// it may disclose. An address stop applies across the organization, regardless of unit.
pub async fn opt_outs(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    email: Option<&[u8; 32]>,
    phone: Option<&[u8; 32]>,
) -> Result<OptOuts, DbError> {
    use crate::candidates::identity::ProofKind;
    let org = tx.organization_id().as_uuid();
    let candidate = sqlx::query_scalar::<_, i64>(&tenant_sql(
        "SELECT (extract(epoch FROM outreach_opted_out_at) * 1000000)::bigint
         FROM outreach_candidate_opt_outs WHERE /*tenant*/organization_id = $1
           AND business_unit_id = $2 AND candidate_id = $3",
    ))
    .bind(org)
    .bind(unit.as_uuid())
    .bind(candidate.as_uuid())
    .fetch_optional(tx.conn())
    .await?
    .map(from_micros);
    let rows = sqlx::query(&tenant_sql(
        "SELECT address_kind, business_unit_id, (extract(epoch FROM created_at) * 1000000)::bigint AS at
         FROM outreach_opt_outs WHERE /*tenant*/organization_id = $1
           AND ((address_kind = 'email' AND address_hash = $2)
             OR (address_kind = 'phone' AND address_hash = $3))
         ORDER BY created_at DESC",
    ))
    .bind(org).bind(email.map(|hash| hash.as_slice())).bind(phone.map(|hash| hash.as_slice()))
    .fetch_all(tx.conn()).await?;
    let mut addresses = Vec::with_capacity(rows.len());
    for row in rows {
        addresses.push(AddressStop {
            kind: ProofKind::parse(row.try_get("address_kind")?)
                .ok_or_else(|| DbError::Query("invalid outreach address kind".into()))?,
            unit: row
                .try_get::<Option<uuid::Uuid>, _>("business_unit_id")?
                .map(BusinessUnitId::from_uuid),
            at: from_micros(row.try_get("at")?),
        });
    }
    Ok(OptOuts {
        candidate,
        addresses,
    })
}

/// Called under the candidate lock after normalization. A newly added address
/// cannot invalidate an enrollment that never held that kind of address.
pub async fn recipient_changed(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    email_changed: bool,
    phone_changed: bool,
    at: Timestamp,
    actor: Actor,
) -> Result<(), DbError> {
    let ended = sqlx::query_scalar::<_, uuid::Uuid>(&tenant_sql(
        "WITH ended AS (
            UPDATE outreach_enrollments SET status = 'completed', end_reason = 'recipient_changed',
                ended_at = to_timestamp($4::float8 / 1000000)
            WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
                AND status = 'active'
                AND (($5 AND email_hash IS NOT NULL) OR ($6 AND phone_hash IS NOT NULL))
            RETURNING id
        ), cancelled AS (
        UPDATE outreach_messages SET status = 'cancelled', outcome_code = 'recipient_changed',
            updated_at = to_timestamp($4::float8 / 1000000)
        WHERE organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
            AND enrollment_id IN (SELECT id FROM ended) AND status = 'scheduled'
        )
        SELECT id FROM ended",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(unit.as_uuid())
    .bind(candidate.as_uuid())
    .bind(micros(at))
    .bind(email_changed)
    .bind(phone_changed)
    .fetch_all(tx.conn())
    .await?;
    audit_completion(
        tx,
        unit,
        candidate,
        &ended,
        EndReason::RecipientChanged,
        actor,
        at,
    )
    .await
}

async fn audit_completion(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    ended: &[uuid::Uuid],
    end_reason: EndReason,
    actor: Actor,
    at: Timestamp,
) -> Result<(), DbError> {
    if ended.is_empty() {
        return Ok(());
    }
    let entries: Vec<_> = ended
        .iter()
        .map(|id| NewAuditEntry {
            business_unit_id: Some(unit),
            actor,
            subject: Subject::Candidate(candidate),
            event: AuditEvent::OutreachStatusChanged {
                enrollment_id: crate::ids::OutreachEnrollmentId::from_uuid(*id),
                end_reason,
            },
            trace_id: None,
            occurred_at: at,
        })
        .collect();
    super::audit_logs::append_all(tx, &entries).await
}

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

pub async fn enrollment_candidate(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: crate::ids::OutreachEnrollmentId,
) -> Result<Option<CandidateId>, DbError> {
    let candidate = sqlx::query_scalar::<_, uuid::Uuid>(&tenant_sql(
        "SELECT candidate_id FROM outreach_enrollments
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(unit.as_uuid())
    .bind(id.as_uuid())
    .fetch_optional(tx.conn())
    .await?;
    Ok(candidate.map(CandidateId::from_uuid))
}

/// Read under the candidate lock, before taking address and enrollment locks.
pub async fn enrollment_is_active(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    id: crate::ids::OutreachEnrollmentId,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(&tenant_sql(
        "SELECT status = 'active' FROM outreach_enrollments
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3 AND id = $4",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(unit.as_uuid())
    .bind(candidate.as_uuid())
    .bind(id.as_uuid())
    .fetch_one(tx.conn())
    .await?)
}

pub enum EnrollmentRead {
    One(crate::ids::OutreachEnrollmentId),
    History(CandidateId),
    Latest(JobProspectId),
}

/// Read the timeline and any pending stop in the caller's snapshot. Only the comparison
/// of the reply sender with the destination can leave the repository.
pub async fn enrollments(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    selection: EnrollmentRead,
    key: Option<&crate::messaging::hash_key::HashKey>,
) -> Result<Vec<crate::outreach::OutreachEnrollment>, DbError> {
    let (candidate, enrollment, prospect) = match selection {
        EnrollmentRead::One(id) => (None, Some(id.as_uuid()), None),
        EnrollmentRead::History(id) => (Some(id.as_uuid()), None, None),
        EnrollmentRead::Latest(id) => (None, None, Some(id.as_uuid())),
    };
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
           AND ($5::uuid IS NULL OR e.prospect_id = $5)
         ORDER BY e.enrolled_at DESC, e.id DESC
         LIMIT CASE WHEN $5 IS NOT NULL THEN 1 END",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(unit.as_uuid())
    .bind(candidate)
    .bind(enrollment)
    .bind(prospect)
    .fetch_all(tx.conn())
    .await?;
    let mut rows: Vec<_> = rows.into_iter().map(|row| row.0).collect();
    for row in &mut rows {
        if row.status != EnrollmentStatus::Active {
            continue;
        }
        let key = key.ok_or(DbError::MissingScreeningKey)?;
        let current = super::candidates::get(tx, unit, row.candidate_id)
            .await?
            .ok_or(sqlx::Error::RowNotFound)?;
        let addresses = AddressDigests::of(tx.organization_id(), key, &current);
        if let Some(stop) =
            active_stop(tx, unit, row.candidate_id, row.id.as_uuid(), addresses).await?
        {
            row.status = stop.status;
            row.end_reason = stop.end_reason;
            row.ended_at = Some(stop.ended_at);
            for message in &mut row.timeline {
                if message.status == MessageStatus::Scheduled {
                    message.status = MessageStatus::Cancelled;
                    message.outcome_code = Some(stop.outcome);
                }
            }
        }
    }
    Ok(rows)
}

/// A missing key is distinct from a candidate who has no current address.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AddressDigests {
    email: Option<[u8; 32]>,
    phone: Option<[u8; 32]>,
}

impl AddressDigests {
    pub(crate) fn of(
        org: crate::ids::OrganizationId,
        key: &crate::messaging::hash_key::HashKey,
        candidate: &super::candidates::Candidate,
    ) -> Self {
        use crate::messaging::ChannelKind;
        Self {
            email: candidate
                .email
                .as_deref()
                .map(|value| key.address_digest(org, ChannelKind::Email, value)),
            phone: candidate
                .phone
                .as_deref()
                .map(|value| key.address_digest(org, ChannelKind::Sms, value)),
        }
    }
}

struct EffectiveStop {
    status: EnrollmentStatus,
    end_reason: Option<EndReason>,
    ended_at: String,
    outcome: OutcomeCode,
}

/// A stop can precede the claim that persists its transition. Project its effect from
/// the newest covering stop, including an address added after the enrollment.
async fn active_stop(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    enrollment: uuid::Uuid,
    addresses: AddressDigests,
) -> Result<Option<EffectiveStop>, DbError> {
    let org = tx.organization_id();
    let stop = sqlx::query_as::<_, (bool, Json<String>)>(&tenant_sql(
        "SELECT bool_or(local_stop), to_jsonb(max(stopped_at))
         FROM (
            SELECT true AS local_stop, outreach_opted_out_at AS stopped_at
            FROM outreach_candidate_opt_outs
            WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
            UNION ALL
            SELECT o.business_unit_id IS NOT DISTINCT FROM $2, o.created_at
            FROM outreach_enrollments e
            JOIN outreach_opt_outs o ON o.organization_id = e.organization_id
            WHERE e.organization_id = $1 AND e.business_unit_id = $2 AND e.candidate_id = $3 AND e.id = $4
              AND ((o.address_kind = 'email' AND o.address_hash IN (e.email_hash, $5))
                OR (o.address_kind = 'phone' AND o.address_hash IN (e.phone_hash, $6)))
         ) AS stops HAVING count(*) > 0",
    ))
    .bind(org.as_uuid()).bind(unit.as_uuid()).bind(candidate.as_uuid()).bind(enrollment)
    .bind(addresses.email.as_ref().map(|v| v.as_slice())).bind(addresses.phone.as_ref().map(|v| v.as_slice()))
    .fetch_optional(tx.conn()).await?;
    Ok(stop.map(|(local, Json(ended_at))| EffectiveStop {
        status: if local {
            EnrollmentStatus::Unsubscribed
        } else {
            EnrollmentStatus::Completed
        },
        end_reason: (!local).then_some(EndReason::OptedOutElsewhere),
        ended_at,
        outcome: if local {
            OutcomeCode::Unsubscribed
        } else {
            OutcomeCode::OptedOutElsewhere
        },
    }))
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
    current: &crate::privacy::registry::CurrentKeys,
) -> Result<(serde_json::Value, i64), DbError> {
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
    let rows = sqlx::query(&tenant_sql(
        "SELECT e.id, e.status = 'active' AS active, history.needs_digest,
            jsonb_build_object(
            'sequence', s.name, 'status', e.status, 'end_reason', e.end_reason,
            'reply_channel', e.reply_channel, 'replied_at', e.replied_at,
            'enrolled_at', e.enrolled_at, 'ended_at', e.ended_at,
            'messages', COALESCE(history.messages, '[]'::jsonb)
         ) AS enrollment, history.omitted
         FROM outreach_enrollments e
         JOIN outreach_sequences s ON s.organization_id = e.organization_id
            AND s.business_unit_id = e.business_unit_id AND s.id = e.sequence_id
         CROSS JOIN LATERAL (
            SELECT count(*) FILTER (WHERE NOT visible) AS omitted,
                COALESCE(bool_or(channel <> 'application'), false) AS needs_digest,
                jsonb_agg(jsonb_build_object(
                    'channel', channel, 'direction', direction, 'status', status,
                    'outcome_code', outcome_code, 'subject', subject, 'body', body,
                    'facts_used', facts_used, 'sent_at', sent_at, 'received_at', received_at
                ) ORDER BY created_at, id) FILTER (WHERE visible) AS messages
            FROM (
                SELECT m.*, CASE m.channel
                    WHEN 'application' THEN true
                    WHEN 'email' THEN COALESCE(e.email_hash = $4 AND
                        (m.direction = 'outbound' OR m.reply_sender_hash = $4), false)
                    ELSE COALESCE(e.phone_hash = $5, false)
                END AS visible
                FROM outreach_messages m
                WHERE m.organization_id = e.organization_id AND m.business_unit_id = e.business_unit_id
                  AND m.candidate_id = e.candidate_id AND m.enrollment_id = e.id
            ) AS history_rows
         ) AS history
         WHERE /*tenant*/e.organization_id = $1 AND e.business_unit_id = $2 AND e.candidate_id = $3
         ORDER BY e.enrolled_at DESC, e.id DESC",
    ))
    .bind(tx.organization_id().as_uuid()).bind(unit.as_uuid()).bind(id.as_uuid())
    .bind(current.outreach.as_ref().and_then(|keys| keys.email.as_ref()).map(|hash| hash.as_slice()))
    .bind(current.outreach.as_ref().and_then(|keys| keys.phone.as_ref()).map(|hash| hash.as_slice()))
    .fetch_all(tx.conn()).await?;
    let mut enrollments = Vec::with_capacity(rows.len());
    let mut omitted = 0;
    for row in rows {
        let mut enrollment: serde_json::Value = row.try_get("enrollment")?;
        let active: bool = row.try_get("active")?;
        if current.outreach.is_none() && (active || row.try_get::<bool, _>("needs_digest")?) {
            return Err(DbError::MissingScreeningKey);
        }
        if active {
            let addresses = current.outreach.ok_or(DbError::MissingScreeningKey)?;
            if let Some(stop) = active_stop(tx, unit, id, row.try_get("id")?, addresses).await? {
                enrollment["status"] = serde_json::json!(stop.status);
                enrollment["end_reason"] = serde_json::json!(stop.end_reason);
                enrollment["ended_at"] = serde_json::json!(stop.ended_at);
                let messages = enrollment["messages"]
                    .as_array_mut()
                    .ok_or_else(|| DbError::Query("invalid outreach export history".into()))?;
                for message in messages {
                    if message["status"] == "scheduled" {
                        message["status"] = serde_json::json!(MessageStatus::Cancelled);
                        message["outcome_code"] = serde_json::json!(stop.outcome);
                    }
                }
            }
        }
        enrollments.push(enrollment);
        omitted += row.try_get::<i64, _>("omitted")?;
    }
    Ok((
        serde_json::json!({
            "enrollments": enrollments,
            "sourcing_profile": profile.as_ref().map(|p| &p.facts),
            "lawful_basis": profile.as_ref().and_then(|p| p.basis.as_ref()),
            "privacy_notice_due_at": profile.as_ref().and_then(|p| p.due_at).map(|t| t.to_string()),
            "privacy_notice_given_at": profile.as_ref().and_then(|p| p.given_at).map(|t| t.to_string()),
            "privacy_notice_via": profile.as_ref().and_then(|p| p.via.as_ref()),
            "privacy_notice_version": profile.as_ref().and_then(|p| p.version),
            "prospects": prospects,
        }),
        omitted,
    ))
}

pub async fn erase(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: CandidateId,
    at: Timestamp,
) -> Result<(), DbError> {
    let organization = tx.organization_id().as_uuid();
    // Read the delivery states before removing the addresses and cancelling in-flight steps.
    let ended = sqlx::query_scalar::<_, Option<uuid::Uuid>>(&tenant_sql(
        "WITH retained AS (
            SELECT e.id, e.status AS prior_status,
                CASE WHEN bool_or(m.channel = 'email') THEN e.email_hash END AS email,
                CASE WHEN bool_or(m.channel = 'sms') THEN e.phone_hash END AS phone
            FROM outreach_enrollments e
            LEFT JOIN outreach_messages m ON m.organization_id = e.organization_id
                AND m.business_unit_id = e.business_unit_id AND m.candidate_id = e.candidate_id
                AND m.enrollment_id = e.id AND m.status IN ('sending', 'sent', 'delivered')
            WHERE /*tenant*/e.organization_id = $1 AND e.business_unit_id = $2 AND e.candidate_id = $3
            GROUP BY e.id
        )
        UPDATE outreach_enrollments e SET
            status = CASE WHEN status = 'active' THEN 'completed' ELSE status END,
            end_reason = CASE WHEN status = 'active' THEN 'candidate_erased' ELSE end_reason END,
            ended_at = COALESCE(ended_at, to_timestamp($4::float8 / 1000000)),
            stop_email_hash = r.email, stop_phone_hash = r.phone,
            stop_hashes_expire_at = CASE WHEN r.email IS NOT NULL OR r.phone IS NOT NULL
                THEN to_timestamp($4::float8 / 1000000) + interval '180 days' END,
            email_address = NULL, phone_address = NULL, email_hash = NULL, phone_hash = NULL,
            steps_snapshot = (SELECT COALESCE(jsonb_agg(jsonb_build_object(
                'id', step->'id', 'channel', step->'channel', 'wait_days', step->'wait_days'
            ) ORDER BY position), '[]'::jsonb)
            FROM jsonb_array_elements(e.steps_snapshot) WITH ORDINALITY AS steps(step, position))
        FROM retained r
        WHERE e.organization_id = $1 AND e.business_unit_id = $2 AND e.candidate_id = $3 AND e.id = r.id
        RETURNING CASE WHEN r.prior_status = 'active' THEN e.id END",
    ))
    .bind(organization).bind(unit.as_uuid()).bind(id.as_uuid()).bind(micros(at))
    .fetch_all(tx.conn()).await?;
    sqlx::query(&tenant_sql(
        "UPDATE outreach_messages SET
            status = CASE status WHEN 'scheduled' THEN 'cancelled' WHEN 'sending' THEN 'skipped' ELSE status END,
            outcome_code = CASE WHEN status IN ('scheduled', 'sending') THEN 'candidate_erased' ELSE outcome_code END,
            subject = NULL, body = NULL, facts_used = NULL, provider_message_hash = NULL, reply_sender_hash = NULL,
            claim_token = NULL, claimed_until = NULL, updated_at = to_timestamp($4::float8 / 1000000)
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
    ))
    .bind(organization).bind(unit.as_uuid()).bind(id.as_uuid()).bind(micros(at))
    .execute(tx.conn()).await?;
    sqlx::query(&tenant_sql(
        "DELETE FROM outreach_candidate_opt_outs WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
    ))
    .bind(organization).bind(unit.as_uuid()).bind(id.as_uuid())
    .execute(tx.conn()).await?;
    let ended: Vec<_> = ended.into_iter().flatten().collect();
    audit_completion(
        tx,
        unit,
        id,
        &ended,
        EndReason::CandidateErased,
        Actor::System,
        at,
    )
    .await?;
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
    lock_address_set(tx, key, [(email, phone)]).await
}

pub enum LifecycleRows {
    Active,
    History,
}

/// The caller holds the candidate and any proof-number locks. Erasure includes
/// historical destinations because it also scrubs the snapshots of ended enrollments.
pub async fn lock_lifecycle(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    key: Option<&crate::messaging::hash_key::HashKey>,
    current: &[(Option<&str>, Option<&str>)],
    rows: LifecycleRows,
) -> Result<(), DbError> {
    let org = tx.organization_id().as_uuid();
    let history = matches!(rows, LifecycleRows::History);
    let snapshots = sqlx::query_as::<_, (Option<String>, Option<String>)>(&tenant_sql(
        "SELECT DISTINCT email_address, phone_address FROM outreach_enrollments
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
         AND ($4 OR status = 'active')",
    ))
    .bind(org)
    .bind(unit.as_uuid())
    .bind(candidate.as_uuid())
    .bind(history)
    .fetch_all(tx.conn())
    .await?;
    if snapshots.is_empty() {
        return Ok(());
    }
    let key =
        key.ok_or_else(|| DbError::Query("outreach requires the screening hash key".into()))?;
    let addresses = snapshots
        .iter()
        .map(|(email, phone)| (email.as_deref(), phone.as_deref()));
    lock_address_set(tx, key, current.iter().copied().chain(addresses)).await?;
    for query in [
        "SELECT id FROM outreach_enrollments WHERE /*tenant*/organization_id = $1
         AND business_unit_id = $2 AND candidate_id = $3 AND ($4 OR status = 'active')
         ORDER BY id FOR UPDATE",
        "SELECT id FROM outreach_messages WHERE /*tenant*/organization_id = $1
         AND business_unit_id = $2 AND candidate_id = $3 AND ($4 OR status = 'scheduled')
         ORDER BY id FOR UPDATE",
    ] {
        sqlx::query(&tenant_sql(query))
            .bind(org)
            .bind(unit.as_uuid())
            .bind(candidate.as_uuid())
            .bind(history)
            .execute(tx.conn())
            .await?;
    }
    Ok(())
}

async fn lock_address_set<'a>(
    tx: &mut TenantTx,
    key: &crate::messaging::hash_key::HashKey,
    addresses: impl IntoIterator<Item = (Option<&'a str>, Option<&'a str>)>,
) -> Result<(), DbError> {
    use crate::messaging::ChannelKind;
    let organization = tx.organization_id();
    let mut digests = Vec::new();
    for (email, phone) in addresses {
        if let Some(email) = email {
            digests.push(key.address_digest(organization, ChannelKind::Email, email));
        }
        if let Some(phone) = phone {
            for channel in [ChannelKind::Whatsapp, ChannelKind::Sms] {
                digests.push(key.address_digest(organization, channel, phone));
            }
        }
    }
    super::messaging_sessions::lock_addresses(tx, &digests).await
}
