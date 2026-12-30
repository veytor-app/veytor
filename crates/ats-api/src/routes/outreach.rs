//! Business-unit sourcing and outreach contracts.
use ats_core::outreach::{Channel, LawfulBasis, ProspectStatus, SequenceStatus, Step};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use super::candidates::{CandidateLocale, PrivacyNoticeBody, TaxIdRequest};
use super::jobs::FindingBody;
use super::patch::present;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportProfile {
    #[schema(value_type = String, format = "uuid")]
    pub job_id: Uuid,
    #[schema(min_length = 1, max_length = 200)]
    pub full_name: String,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub phone_country_code: Option<String>,
    pub tax_id: Option<TaxIdRequest>,
    pub linkedin_url: Option<String>,
    pub country_code: Option<String>,
    pub locale: Option<CandidateLocale>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>, max_length = 200)]
    pub headline: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>, max_length = 120)]
    pub current_title: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>, max_length = 120)]
    pub current_company: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<Vec<String>>, max_items = 20)]
    pub skills: Option<Option<Vec<String>>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>, max_length = 500)]
    pub profile_url: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>)]
    pub timezone: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>, max_length = 40)]
    pub source_label: Option<Option<String>>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateSourcingProfile {
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>, max_length = 200)]
    pub headline: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>, max_length = 120)]
    pub current_title: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>, max_length = 120)]
    pub current_company: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<Vec<String>>, max_items = 20)]
    pub skills: Option<Option<Vec<String>>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>, max_length = 500)]
    pub profile_url: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>)]
    pub timezone: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>, max_length = 40)]
    pub source_label: Option<Option<String>>,
}

#[derive(Serialize, ToSchema)]
pub struct SourcingFacts {
    #[schema(required = true)]
    pub headline: Option<String>,
    #[schema(required = true)]
    pub current_title: Option<String>,
    #[schema(required = true)]
    pub current_company: Option<String>,
    pub skills: Vec<String>,
    #[schema(required = true)]
    pub profile_url: Option<String>,
    #[schema(required = true)]
    pub timezone: Option<String>,
    #[schema(required = true)]
    pub source_label: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct SourcingProfile {
    #[serde(flatten)]
    pub facts: SourcingFacts,
    pub lawful_basis: Option<LawfulBasis>,
    #[schema(format = "date-time")]
    pub privacy_notice_due_at: Option<String>,
    #[schema(format = "date-time")]
    pub privacy_notice_given_at: Option<String>,
    pub privacy_notice_via: Option<String>,
    pub privacy_notice_version: Option<i32>,
    #[schema(value_type = Option<String>, format = "uuid")]
    pub privacy_notice_message_id: Option<Uuid>,
    pub privacy_notice_address_kind: Option<String>,
    pub privacy_notice_address_hash: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct ProspectCandidate {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(required = true)]
    pub full_name: Option<String>,
    #[schema(required = true)]
    pub email: Option<String>,
    #[schema(required = true)]
    pub phone: Option<String>,
    #[schema(required = true)]
    pub country_code: Option<String>,
    pub anonymized: bool,
    #[schema(required = true)]
    pub privacy_notice: Option<PrivacyNoticeBody>,
}

#[derive(Serialize, ToSchema)]
pub struct ProspectEnrollment {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub status: ats_core::outreach::EnrollmentStatus,
    #[schema(required = true)]
    pub reply_channel: Option<ats_core::outreach::MessageChannel>,
    pub sequence_name: String,
    #[schema(required = true, format = "date-time")]
    pub next_send_at: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct JobProspect {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub job_id: Uuid,
    pub candidate: ProspectCandidate,
    #[schema(required = true)]
    pub sourcing_profile: Option<SourcingFacts>,
    pub status: ProspectStatus,
    #[schema(required = true, value_type = Option<String>, format = "uuid")]
    pub application_id: Option<Uuid>,
    #[schema(required = true)]
    pub enrollment: Option<ProspectEnrollment>,
    #[schema(format = "date-time")]
    pub created_at: String,
}

#[derive(Serialize, ToSchema)]
pub struct ImportedProfile {
    #[schema(value_type = String, format = "uuid")]
    pub candidate_id: Uuid,
    pub candidate_created: bool,
    pub prospect: JobProspect,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AddProspect {
    #[schema(value_type = String, format = "uuid")]
    pub candidate_id: Uuid,
}

#[derive(Serialize, ToSchema)]
pub struct ProspectList {
    pub items: Vec<JobProspect>,
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateSequence {
    #[schema(min_length = 1, max_length = 120)]
    pub name: String,
    pub locale: CandidateLocale,
    #[schema(min_items = 1, max_items = 5)]
    pub steps: Vec<Step>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateSequence {
    #[schema(value_type = Option<String>, min_length = 1, max_length = 120, nullable = false)]
    #[serde(default, deserialize_with = "present")]
    pub name: Option<Option<String>>,
    #[schema(value_type = Option<CandidateLocale>, nullable = false)]
    #[serde(default, deserialize_with = "present")]
    pub locale: Option<Option<CandidateLocale>>,
    #[schema(value_type = Option<Vec<Step>>, min_items = 1, max_items = 5, nullable = false)]
    #[serde(default, deserialize_with = "present")]
    pub steps: Option<Option<Vec<Step>>>,
}

#[derive(Serialize, ToSchema)]
pub struct OutreachSequence {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub job_id: Uuid,
    pub name: String,
    pub locale: CandidateLocale,
    pub status: SequenceStatus,
    pub steps: Vec<Step>,
    pub findings: Vec<FindingBody>,
    #[schema(format = "date-time")]
    pub created_at: String,
    #[schema(format = "date-time")]
    pub updated_at: String,
}

#[derive(Serialize, ToSchema)]
pub struct SequenceList {
    pub items: Vec<OutreachSequence>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PreviewSequence {
    #[schema(value_type = String, format = "uuid")]
    pub prospect_id: Uuid,
}

#[derive(Serialize, ToSchema)]
pub struct PreviewStep {
    #[schema(value_type = String, format = "uuid")]
    pub step_id: Uuid,
    pub channel: Channel,
    #[schema(required = true)]
    pub subject: Option<String>,
    #[schema(required = true)]
    pub body: Option<String>,
    pub whatsapp_parameters: Vec<Option<String>>,
    pub facts_used: Vec<ats_core::outreach::render::FactUse>,
    pub missing_facts: Vec<String>,
    pub footer_included: bool,
}

#[derive(Serialize, ToSchema)]
pub struct SequencePreview {
    pub steps: Vec<PreviewStep>,
}
use super::{candidates, masking::PersonMasker};
use crate::{
    app::AppState,
    auth::BusinessUnitScope,
    error::{ApiError, ApiJson, FieldError, ProblemDetails},
    request_id::RequestId,
};
use ats_core::{
    auth::permissions::{BusinessUnitFilter, UnitPermission},
    candidates::{
        Activity, CandidateDraft,
        write::{self, Change, Controller, NewCandidate},
    },
    country_packs::{CountryCode, FieldKind, NoticeLocale, Severity},
    extensions::pii::PiiField,
    ids::{BusinessUnitId, CandidateId, JobId, JobProspectId, OutreachSequenceId},
    jobs::{self, guardrail::JobGuardrail},
    privacy::audit::{AuditEvent, NewAuditEntry, Subject},
    queue::ResumeQueue,
    repo::{
        self,
        outreach::{self, EnrollmentRead, Facts, Prospect, Sequence},
    },
    tenancy::TenantTx,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};

fn invalid(pointer: &str) -> ApiError {
    ApiError::Validation(vec![FieldError::with_code(
        pointer,
        "outreach.invalid",
        "Check the value of this field.",
    )])
}

fn parse_id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::try_parse(raw).map_err(|_| ApiError::NotFound)
}

async fn audit(
    tx: &mut TenantTx,
    scope: &BusinessUnitScope,
    subject: Subject,
    event: AuditEvent,
    at: jiff::Timestamp,
) -> Result<(), ApiError> {
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(scope.business_unit.id),
            actor: scope.ctx.actor(),
            subject,
            event,
            trace_id: None,
            occurred_at: at,
        },
    )
    .await?;
    Ok(())
}

fn check_profile(facts: &Facts) -> Result<(), ApiError> {
    for (pointer, value, max) in [
        ("/headline", &facts.headline, 200),
        ("/current_title", &facts.current_title, 120),
        ("/current_company", &facts.current_company, 120),
        ("/profile_url", &facts.profile_url, 500),
    ] {
        if value
            .as_ref()
            .is_some_and(|s| s.trim().is_empty() || s.contains('\0') || s.chars().count() > max)
        {
            return Err(invalid(pointer));
        }
    }
    if facts.profile_url.as_ref().is_some_and(|s| {
        !s.starts_with("https://")
            || s.chars().any(char::is_whitespace)
            || s.parse::<axum::http::Uri>()
                .ok()
                .and_then(|uri| uri.authority().cloned())
                .is_none()
    }) {
        return Err(invalid("/profile_url"));
    }
    if facts.source_label.as_ref().is_some_and(|s| {
        s.is_empty()
            || s.len() > 40
            || !s
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    }) {
        return Err(invalid("/source_label"));
    }
    if facts
        .timezone
        .as_ref()
        .is_some_and(|s| ats_core::scheduling::tz::zone(s).is_err())
    {
        return Err(invalid("/timezone"));
    }
    Ok(())
}

impl UpdateSourcingProfile {
    fn apply(self, mut facts: Facts) -> Result<Facts, ApiError> {
        if let Some(value) = self.headline {
            facts.headline = value;
        }
        if let Some(value) = self.current_title {
            facts.current_title = value;
        }
        if let Some(value) = self.current_company {
            facts.current_company = value;
        }
        if let Some(value) = self.profile_url {
            facts.profile_url = value;
        }
        if let Some(value) = self.timezone {
            facts.timezone = value;
        }
        if let Some(value) = self.source_label {
            facts.source_label = value;
        }
        if let Some(skills) = self.skills {
            let mut seen = std::collections::HashSet::new();
            facts.skills.clear();
            for (i, skill) in skills.unwrap_or_default().into_iter().enumerate() {
                let skill = skill.trim();
                if skill.is_empty() || skill.contains('\0') || skill.chars().count() > 60 {
                    return Err(invalid(&format!("/skills/{i}")));
                }
                if seen.insert(skill.to_lowercase()) {
                    facts.skills.push(skill.to_owned());
                }
            }
            if facts.skills.len() > 20 {
                return Err(invalid("/skills"));
            }
        }
        check_profile(&facts)?;
        Ok(facts)
    }
}

impl From<Facts> for SourcingFacts {
    fn from(facts: Facts) -> Self {
        Self {
            headline: facts.headline,
            current_title: facts.current_title,
            current_company: facts.current_company,
            skills: facts.skills,
            profile_url: facts.profile_url,
            timezone: facts.timezone,
            source_label: facts.source_label,
        }
    }
}

impl From<outreach::Profile> for SourcingProfile {
    fn from(profile: outreach::Profile) -> Self {
        Self {
            facts: profile.facts.into(),
            lawful_basis: profile.basis,
            privacy_notice_due_at: profile.due_at.map(|t| t.to_string()),
            privacy_notice_given_at: profile.given_at.map(|t| t.to_string()),
            privacy_notice_via: profile.via,
            privacy_notice_version: profile.version,
            privacy_notice_message_id: profile.message_id,
            privacy_notice_address_kind: profile.address_kind,
            privacy_notice_address_hash: profile.address_hash,
        }
    }
}

fn masker<'a>(state: &'a AppState, scope: &'a BusinessUnitScope) -> PersonMasker<'a> {
    PersonMasker {
        masker: state.extensions.pii_masker.as_ref(),
        viewer: scope.ctx.viewer(),
        business_unit: scope.business_unit.id,
    }
}

// A free-text fact may contain any PII field, including one masked elsewhere.
fn sees_facts(mask: &PersonMasker<'_>) -> bool {
    mask.masker
        .reveals(mask.viewer, mask.business_unit, &PiiField::ALL)
}

fn profile_body(
    state: &AppState,
    scope: &BusinessUnitScope,
    profile: outreach::Profile,
) -> SourcingProfile {
    if sees_facts(&masker(state, scope)) {
        return profile.into();
    }
    SourcingProfile {
        facts: Facts::default().into(),
        lawful_basis: None,
        privacy_notice_due_at: None,
        privacy_notice_given_at: None,
        privacy_notice_via: None,
        privacy_notice_version: None,
        privacy_notice_message_id: None,
        privacy_notice_address_kind: None,
        privacy_notice_address_hash: None,
    }
}

async fn prospect_body(
    tx: &mut TenantTx,
    state: &AppState,
    scope: &BusinessUnitScope,
    row: Prospect,
) -> Result<JobProspect, ApiError> {
    let unit = scope.business_unit.id;
    let candidate = repo::candidates::get(tx, unit, row.candidate)
        .await?
        .ok_or(ApiError::NotFound)?;
    let mask = masker(state, scope);
    let visible = sees_facts(&mask);
    let sourcing_profile = if visible {
        outreach::profile(tx, unit, candidate.id)
            .await?
            .map(|profile| profile.facts.into())
    } else {
        None
    };
    let enrollment = outreach::enrollments(
        tx,
        unit,
        EnrollmentRead::Latest(row.id),
        state.screening_hash_key.as_ref(),
    )
    .await?
    .pop()
    .map(|item| {
        let next_send_at = item
            .timeline
            .iter()
            .filter(|m| m.status == ats_core::outreach::MessageStatus::Scheduled)
            .filter_map(|m| m.send_at.clone())
            .min();
        ProspectEnrollment {
            id: item.id.as_uuid(),
            status: item.status,
            reply_channel: item.reply_channel,
            sequence_name: item.sequence.name,
            next_send_at,
        }
    });
    let mut masked = Vec::new();
    Ok(JobProspect {
        id: row.id.as_uuid(),
        job_id: row.job.as_uuid(),
        status: row.status,
        application_id: row.application,
        created_at: row.created_at.to_string(),
        enrollment,
        sourcing_profile,
        candidate: ProspectCandidate {
            id: candidate.id.as_uuid(),
            anonymized: candidate.is_anonymized(),
            full_name: mask.optional_field(
                PiiField::FullName,
                "full_name",
                candidate.full_name.as_deref(),
                &mut masked,
            ),
            email: mask.optional_field(
                PiiField::Email,
                "email",
                candidate.email.as_deref(),
                &mut masked,
            ),
            phone: mask.optional_field(
                PiiField::Phone,
                "phone",
                candidate.phone.as_deref(),
                &mut masked,
            ),
            country_code: candidate
                .country
                .filter(|_| visible)
                .map(|code| code.as_str().to_owned()),
            privacy_notice: candidate.privacy_notice.filter(|_| visible).map(|notice| {
                PrivacyNoticeBody {
                    status: notice.status.as_str().to_owned(),
                    outcome: notice.outcome.map(|outcome| outcome.as_str().to_owned()),
                    due_at: notice.due_at.map(|t| t.to_string()),
                    at: notice.at.map(|t| t.to_string()),
                    overdue: notice.is_overdue(state.clock.now()),
                }
            }),
        },
    })
}

async fn open_job(tx: &mut TenantTx, unit: BusinessUnitId, id: JobId) -> Result<(), ApiError> {
    let job = repo::jobs::get_for_share(tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    if !jobs::accepts_applications(&job) {
        return Err(ApiError::JobStateConflict { status: job.status });
    }
    Ok(())
}

async fn lock_candidate(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: CandidateId,
) -> Result<repo::candidates::Candidate, ApiError> {
    let candidate = repo::candidates::get_for_update(tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    if candidate.is_anonymized() {
        return Err(ApiError::CandidateAnonymized);
    }
    Ok(candidate)
}

fn check_profile_read(scope: &BusinessUnitScope) -> Result<(), ApiError> {
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::CandidatesRead)?;
    scope
        .ctx
        .require_in(unit, UnitPermission::CandidatesPiiRead)?;
    Ok(())
}

#[derive(Deserialize)]
pub struct ProspectQuery {
    status: Option<ProspectStatus>,
    cursor: Option<String>,
}

/// Read sourcing facts and notice evidence. Requires candidates.read and candidates.pii.read.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/sourcing-profile", tag = "outreach", operation_id = "getSourcingProfile",
    params(("business_unit_id" = String, Path, format = "uuid"), ("candidate_id" = String, Path, format = "uuid")),

    responses(
        (status = 200, description = "Read sourcing facts and notice evidence.", body = SourcingProfile),

        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside this unit or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    )
)]
pub async fn get_sourcing_profile(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<Json<SourcingProfile>, ApiError> {
    let unit = scope.business_unit.id;
    check_profile_read(&scope)?;
    let id = candidates::candidate_id(&raw)?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let profile = outreach::profile(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    Ok(Json(profile_body(&state, &scope, profile)))
}

/// Update the supplied sourcing facts. Requires outreach.manage.
#[utoipa::path(
    put, path = "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/sourcing-profile", tag = "outreach", operation_id = "putSourcingProfile",
    params(("business_unit_id" = String, Path, format = "uuid"), ("candidate_id" = String, Path, format = "uuid")),
    request_body = UpdateSourcingProfile,
    responses(
        (status = 200, description = "Update the supplied sourcing facts.", body = SourcingProfile),

        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside this unit or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "The requested change conflicts with the current state.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    )
)]
pub async fn put_sourcing_profile(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,

    ApiJson(request): ApiJson<UpdateSourcingProfile>,
) -> Result<Json<SourcingProfile>, ApiError> {
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::OutreachManage)?;
    let id = candidates::candidate_id(&raw)?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    lock_candidate(&mut tx, unit, id).await?;
    let old = outreach::profile(&mut tx, unit, id)
        .await?
        .map(|p| p.facts)
        .unwrap_or_default();
    let facts = request.apply(old)?;
    outreach::save_profile(
        &mut tx,
        unit,
        id,
        outreach::ProfileWrite {
            facts: &facts,
            basis: None,
            due_at: None,
            by: scope.ctx.created_by(),
            at: state.clock.now(),
        },
    )
    .await?;
    let profile = outreach::profile(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok(Json(profile_body(&state, &scope, profile)))
}

/// Read a job's Sourced list, newest first. Requires outreach.read.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/prospects", tag = "outreach", operation_id = "listProspects",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid"), ("status" = Option<ProspectStatus>, Query), ("cursor" = Option<String>, Query)),

    responses(
        (status = 200, description = "Read a job's Sourced list, newest first.", body = ProspectList),

        (status = 400, description = "Malformed query.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside this unit or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    )
)]
pub async fn list_prospects(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,

    Query(query): Query<ProspectQuery>,
) -> Result<Json<ProspectList>, ApiError> {
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::OutreachRead)?;
    let job = super::jobs::job_id(&raw)?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    repo::jobs::get(&mut tx, unit, job)
        .await?
        .ok_or(ApiError::NotFound)?;
    let cursor = query
        .cursor
        .as_deref()
        .map(|text| {
            let c =
                ats_core::candidates::ListCursor::decode(text).ok_or_else(|| invalid("/cursor"))?;
            Ok::<_, ApiError>((c.created_at, JobProspectId::from_uuid(c.id.as_uuid())))
        })
        .transpose()?;
    let mut rows = outreach::list(&mut tx, unit, job, query.status, cursor).await?;
    let next_cursor = if rows.len() > 50 {
        rows.pop();
        rows.last().map(|row| {
            ats_core::candidates::ListCursor {
                created_at: row.created_at,
                id: CandidateId::from_uuid(row.id.as_uuid()),
            }
            .encode()
        })
    } else {
        None
    };
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        items.push(prospect_body(&mut tx, &state, &scope, row).await?);
    }
    Ok(Json(ProspectList { items, next_cursor }))
}

/// Add an existing candidate to a job. Requires outreach.manage.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/prospects", tag = "outreach", operation_id = "addProspect",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid")),
    request_body = AddProspect,
    responses(
        (status = 201, description = "Add an existing candidate to a job.", body = JobProspect),

        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside this unit or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "The requested change conflicts with the current state.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    )
)]
pub async fn add_prospect(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,

    ApiJson(request): ApiJson<AddProspect>,
) -> Result<(StatusCode, Json<JobProspect>), ApiError> {
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::OutreachManage)?;
    let job = super::jobs::job_id(&raw)?;
    let id = CandidateId::from_uuid(request.candidate_id);
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    lock_candidate(&mut tx, unit, id).await?;
    open_job(&mut tx, unit, job).await?;
    let now = state.clock.now();
    let (row, added) = outreach::add(&mut tx, unit, job, id, scope.ctx.created_by(), now).await?;
    if !added {
        return Err(ApiError::Conflict {
            detail: "This candidate is already on the Sourced list.",
        });
    }
    audit(
        &mut tx,
        &scope,
        Subject::Candidate(id),
        AuditEvent::OutreachProspectAdded {
            job_id: job,
            prospect_id: row.id,
        },
        now,
    )
    .await?;
    let body = prospect_body(&mut tx, &state, &scope, row).await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok((StatusCode::CREATED, Json(body)))
}

/// Dismiss a sourced prospect. Requires outreach.manage.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/prospects/{prospect_id}/dismiss", tag = "outreach", operation_id = "dismissProspect",
    params(("business_unit_id" = String, Path, format = "uuid"), ("prospect_id" = String, Path, format = "uuid")),

    responses(
        (status = 200, description = "Dismiss a sourced prospect.", body = JobProspect),

        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside this unit or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "The requested change conflicts with the current state.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    )
)]
pub async fn dismiss_prospect(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<Json<JobProspect>, ApiError> {
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::OutreachManage)?;
    let id = JobProspectId::from_uuid(parse_id(&raw)?);
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let row = outreach::prospect(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    lock_candidate(&mut tx, unit, row.candidate).await?;
    let now = state.clock.now();
    if !outreach::dismiss(&mut tx, unit, id, now).await? {
        return Err(ApiError::Conflict {
            detail: "Only a sourced prospect without an active enrollment can be dismissed.",
        });
    }
    audit(
        &mut tx,
        &scope,
        Subject::Candidate(row.candidate),
        AuditEvent::OutreachProspectDismissed {
            job_id: row.job,
            prospect_id: id,
        },
        now,
    )
    .await?;
    let row = outreach::prospect(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    let body = prospect_body(&mut tx, &state, &scope, row).await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok(Json(body))
}
/// Import a candidate into a job's Sourced list. Requires outreach.manage.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/crm/import-profile", tag = "outreach", operation_id = "importProfile",
    params(("business_unit_id" = String, Path, format = "uuid")),
    request_body = ImportProfile,
    responses(
        (status = 201, description = "Import a candidate into a job's Sourced list.", body = ImportedProfile),
        (status = 200, description = "An existing candidate was matched.", body = ImportedProfile),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside this unit or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "The requested change conflicts with the current state.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Import quota exceeded.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    )
)]
pub async fn import_profile(
    State(state): State<AppState>,
    scope: BusinessUnitScope,

    request_id: Option<Extension<RequestId>>,

    ApiJson(request): ApiJson<ImportProfile>,
) -> Result<(StatusCode, Json<ImportedProfile>), ApiError> {
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::OutreachManage)?;
    let now = state.clock.now();
    let job = JobId::from_uuid(request.job_id);
    // Register the producer before taking tenant locks. A résumé can arrive
    // between a preflight read and the locked contact change.
    let resumes = if request.phone.is_some() || request.email.is_some() {
        Some(state.resume_queue().await? as &dyn ResumeQueue)
    } else {
        None
    };
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    if let Some(retry_after) =
        outreach::import_retry_after(&mut tx, scope.ctx.created_by(), now).await?
    {
        return Err(ApiError::RateLimited { retry_after });
    }
    let (unit_country, days) = repo::business_units::retention_for_share(&mut tx, unit)
        .await?
        .ok_or(ApiError::NotFound)?;
    let valid = candidates::validate(
        &state,
        &scope,
        &unit_country,
        CandidateDraft {
            full_name: request.full_name,
            email: request.email,
            phone: request.phone,
            phone_country_code: request.phone_country_code,
            tax_id: request.tax_id.map(Into::into),
            linkedin_url: request.linkedin_url,
            country_code: request.country_code,
            locale: request
                .locale
                .map(|locale| NoticeLocale::from(locale).as_str().to_owned()),
            postal_code: None,
        },
    )?;
    let patch = UpdateSourcingProfile {
        headline: request.headline,
        current_title: request.current_title,
        current_company: request.current_company,
        skills: request.skills,
        profile_url: request.profile_url,
        timezone: request.timezone,
        source_label: request.source_label,
    };
    let holders = repo::candidates::conflicts(&mut tx, unit, None, (&valid).into()).await?;
    let conflicts = candidates::visible_conflicts(&state, &scope, holders.clone());
    let matched = holders.first().map(|h| h.candidate_id);
    if conflicts.len() != holders.len() || holders.iter().any(|h| Some(h.candidate_id) != matched) {
        return Err(ApiError::CandidateKeyHeld { conflicts });
    }
    let writer = candidates::writer(&state, &scope, &request_id, now);
    let controller = Controller {
        country_code: &unit_country,
        retention_days: days,
    };
    let due_at = matched
        .is_none()
        .then(|| ats_core::outreach::notice_deadline(now));
    let mut fields = Vec::new();
    let written = if let Some(id) = matched {
        let current = lock_candidate(&mut tx, unit, id).await?;
        let stored = current.fields().ok_or(ApiError::CandidateAnonymized)?;
        let mut merged = stored.clone();
        let current_holders =
            repo::candidates::conflicts(&mut tx, unit, None, (&valid).into()).await?;
        if current_holders != holders {
            return Err(ApiError::CandidateKeyHeld {
                conflicts: candidates::visible_conflicts(&state, &scope, current_holders),
            });
        }
        if merged.email.is_none() && valid.email.is_some() {
            merged.email = valid.email.clone();
            fields.push("email");
        }
        if merged.phone.is_none() && valid.phone.is_some() {
            merged.phone = valid.phone.clone();
            fields.push("phone");
        }
        if merged.tax_id.is_none() && valid.tax_id.is_some() {
            merged.tax_id = valid.tax_id.clone();
            fields.push("tax_id");
        }
        if merged.linkedin_url.is_none() && valid.linkedin_url.is_some() {
            merged.linkedin_url = valid.linkedin_url.clone();
            fields.push("linkedin_url");
        }
        if merged.country.is_none() && valid.country.is_some() {
            merged.country = valid.country;
            fields.push("country_code");
        }
        write::update(
            &mut tx,
            &writer,
            Change {
                current: &current,
                stored: &stored,
                fields: &merged,
                preferences: None,
                controller,
                activity: Activity::Now,
                resumes,
            },
        )
        .await
    } else {
        fields.push("full_name");
        if valid.email.is_some() {
            fields.push("email");
        }
        if valid.phone.is_some() {
            fields.push("phone");
        }
        if valid.tax_id.is_some() {
            fields.push("tax_id");
        }
        if valid.linkedin_url.is_some() {
            fields.push("linkedin_url");
        }
        if valid.country.is_some() {
            fields.push("country_code");
        }
        write::create_sourced(
            &mut tx,
            &writer,
            NewCandidate {
                fields: &valid,
                preferences: None,
                controller,
                created_by: scope.ctx.created_by(),
                activity: Activity::Now,
            },
            due_at.ok_or_else(|| ApiError::internal("Missing source notice deadline"))?,
        )
        .await
    };
    let written = match written {
        Ok(written) => written,
        Err(error) => {
            drop(tx);
            return Err(candidates::refused(&state, &scope, matched, &valid, error).await);
        }
    };
    let id = written.candidate.id;
    open_job(&mut tx, unit, job).await?;
    let current = outreach::profile(&mut tx, unit, id)
        .await?
        .map(|p| p.facts)
        .unwrap_or_default();
    let facts = patch.apply(current)?;
    let country = CountryCode::parse(&unit_country)
        .ok_or_else(|| ApiError::internal("Unknown unit country"))?;
    let rules = ats_core::country_packs::outreach::resolve(written.candidate.country, country);
    let lawful_basis: LawfulBasis = serde_json::from_str(rules.basis)
        .map_err(|_| ApiError::internal("Invalid outreach pack"))?;
    let basis = if lawful_basis.basis == "legitimate_interest" {
        "legitimate_interest"
    } else {
        "not_required"
    };
    let citation = rules.citation;
    let pack = rules.id;
    let version = lawful_basis.version;
    outreach::save_profile(
        &mut tx,
        unit,
        id,
        outreach::ProfileWrite {
            facts: &facts,
            basis: Some(&lawful_basis),
            due_at,
            by: scope.ctx.created_by(),
            at: now,
        },
    )
    .await?;
    let (row, _) = outreach::add(&mut tx, unit, job, id, scope.ctx.created_by(), now).await?;
    let candidate_created = matched.is_none();
    audit(
        &mut tx,
        &scope,
        Subject::Candidate(id),
        AuditEvent::OutreachProfileImported {
            job_id: job,
            prospect_id: row.id,
            candidate_created,
            basis,
            citation,
            pack,
            version,
            fields,
        },
        now,
    )
    .await?;
    let prospect = prospect_body(&mut tx, &state, &scope, row).await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    candidates::send_key_notices(
        &state,
        scope.ctx.organization_id,
        written.after_commit.key_notices,
    );
    Ok((
        if candidate_created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        Json(ImportedProfile {
            candidate_id: id.as_uuid(),
            candidate_created,
            prospect,
        }),
    ))
}
fn validate_sequence(
    row: &mut Sequence,
    job: &repo::jobs::Job,
    origin: &str,
) -> Result<(), ApiError> {
    let mut findings = Vec::new();
    if row.name.trim().is_empty() || row.name.contains('\0') || row.name.chars().count() > 120 {
        return Err(invalid("/name"));
    }
    if !(1..=5).contains(&row.steps.len()) {
        return Err(invalid("/steps"));
    }
    let mut ids = std::collections::HashSet::new();
    for (index, step) in row.steps.iter().enumerate() {
        let pointer = format!("/steps/{index}");
        if !ids.insert(step.id) {
            return Err(invalid(&format!("{pointer}/id")));
        }
        if step.wait_days > 30 || (step.wait_days == 0) != (index == 0) {
            return Err(invalid(&format!("{pointer}/wait_days")));
        }
        let has_text = |s: &Option<String>, max| {
            s.as_ref().is_some_and(|s| {
                !s.trim().is_empty() && !s.contains('\0') && s.chars().count() <= max
            })
        };
        match step.channel {
            Channel::Email => {
                if !has_text(&step.subject, 200) {
                    return Err(invalid(&format!("{pointer}/subject")));
                }
                if !has_text(&step.body, 5000) {
                    return Err(invalid(&format!("{pointer}/body")));
                }
            }
            Channel::Sms => {
                if !has_text(&step.body, 1000) {
                    return Err(invalid(&format!("{pointer}/body")));
                }
            }
            Channel::Whatsapp => {
                let template = step
                    .whatsapp_template
                    .as_ref()
                    .ok_or_else(|| invalid(&format!("{pointer}/whatsapp_template")))?;
                for (field, value) in [("name", &template.name), ("language", &template.language)] {
                    if value.trim().is_empty() || value.contains('\0') {
                        return Err(invalid(&format!("{pointer}/whatsapp_template/{field}")));
                    }
                }
                for (i, parameter) in template.parameters.iter().enumerate() {
                    if !ats_core::outreach::render::is_parameter(parameter) {
                        return Err(invalid(&format!(
                            "{pointer}/whatsapp_template/parameters/{i}"
                        )));
                    }
                }
            }
        }
        if step.channel != Channel::Email && step.subject.is_some() {
            return Err(invalid(&format!("{pointer}/subject")));
        }
        if step.channel == Channel::Whatsapp && step.body.is_some() {
            return Err(invalid(&format!("{pointer}/body")));
        }
        if step.channel != Channel::Whatsapp && step.whatsapp_template.is_some() {
            return Err(invalid(&format!("{pointer}/whatsapp_template")));
        }
        for (field, text) in [("subject", &step.subject), ("body", &step.body)] {
            let Some(text) = text else { continue };
            let path = format!("{pointer}/{field}");
            let max = ats_core::outreach::render::max_length(text).ok_or_else(|| invalid(&path))?;
            if step.channel == Channel::Sms
                && max + ats_core::outreach::render::sms_footer_bound(origin) > 1600
            {
                return Err(invalid(&path));
            }
            for mut finding in JobGuardrail::check_text(
                text,
                job.content.location.country,
                FieldKind::Text,
                job.content.language,
            ) {
                if finding.severity == Severity::Block {
                    return Err(ApiError::Validation(vec![FieldError::with_code(
                        path,
                        finding.code(),
                        "This wording is blocked by the job guardrail.",
                    )]));
                }
                finding.pointer = path.clone();
                findings.push(
                    serde_json::to_value(super::jobs::finding_body(finding))
                        .map_err(ApiError::internal)?,
                );
            }
        }
    }
    row.findings = findings;
    Ok(())
}

fn sequence_body(row: Sequence) -> Result<OutreachSequence, ApiError> {
    let locale = NoticeLocale::parse(&row.locale)
        .ok_or_else(|| ApiError::internal("Invalid sequence locale"))?;
    Ok(OutreachSequence {
        id: row.id.as_uuid(),
        job_id: row.job.as_uuid(),
        name: row.name,
        locale: locale.into(),
        status: row.status,
        steps: row.steps,
        findings: row
            .findings
            .into_iter()
            .map(serde_json::from_value)
            .collect::<Result<_, _>>()
            .map_err(ApiError::internal)?,
        created_at: row.created_at.to_string(),
        updated_at: row.updated_at.to_string(),
    })
}

async fn load_sequence(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    raw: &str,
    lock: bool,
) -> Result<(Sequence, repo::jobs::Job), ApiError> {
    let id = OutreachSequenceId::from_uuid(parse_id(raw)?);
    let row = outreach::sequence(tx, unit, id, lock)
        .await?
        .ok_or(ApiError::NotFound)?;
    let job = if lock {
        repo::jobs::get_for_share(tx, unit, row.job).await?
    } else {
        repo::jobs::get(tx, unit, row.job).await?
    }
    .ok_or(ApiError::NotFound)?;
    Ok((row, job))
}

/// List a job's outreach sequences. Requires outreach.read.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/outreach-sequences", tag = "outreach", operation_id = "listOutreachSequences",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid")),

    responses(
        (status = 200, description = "List a job's outreach sequences.", body = SequenceList),

        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside this unit or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    )
)]
pub async fn list_sequences(
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<Json<SequenceList>, ApiError> {
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::OutreachRead)?;
    let id = super::jobs::job_id(&raw)?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    repo::jobs::get(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    let items = outreach::sequences(&mut tx, unit, id)
        .await?
        .into_iter()
        .map(sequence_body)
        .collect::<Result<_, _>>()?;
    Ok(Json(SequenceList { items }))
}

/// Read an outreach sequence. Requires outreach.read.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}", tag = "outreach", operation_id = "getOutreachSequence",
    params(("business_unit_id" = String, Path, format = "uuid"), ("sequence_id" = String, Path, format = "uuid")),

    responses(
        (status = 200, description = "Read an outreach sequence.", body = OutreachSequence),

        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside this unit or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    )
)]
pub async fn get_sequence(
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<Json<OutreachSequence>, ApiError> {
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::OutreachRead)?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let row = outreach::sequence(
        &mut tx,
        unit,
        OutreachSequenceId::from_uuid(parse_id(&raw)?),
        false,
    )
    .await?
    .ok_or(ApiError::NotFound)?;
    Ok(Json(sequence_body(row)?))
}

/// Create a draft outreach sequence. Requires outreach.manage.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/outreach-sequences", tag = "outreach", operation_id = "createOutreachSequence",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid")),
    request_body = CreateSequence,
    responses(
        (status = 201, description = "Create a draft outreach sequence.", body = OutreachSequence),

        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside this unit or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "The requested change conflicts with the current state.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    )
)]
pub async fn create_sequence(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,

    ApiJson(request): ApiJson<CreateSequence>,
) -> Result<(StatusCode, Json<OutreachSequence>), ApiError> {
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::OutreachManage)?;
    let id = super::jobs::job_id(&raw)?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let job = repo::jobs::get_for_share(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    let now = state.clock.now();
    let mut row = Sequence {
        id: OutreachSequenceId::new(),
        job: id,
        name: request.name.trim().to_owned(),
        locale: NoticeLocale::from(request.locale).as_str().to_owned(),
        steps: request.steps,
        findings: Vec::new(),
        status: SequenceStatus::Draft,
        created_at: now,
        updated_at: now,
    };

    let event = AuditEvent::OutreachSequenceCreated {
        sequence_id: row.id,
        job_id: id,
        fields: vec!["name", "locale", "steps"],
    };
    validate_sequence(
        &mut row,
        &job,
        state.auth.public_origin.as_deref().unwrap_or_default(),
    )?;
    outreach::create_sequence(&mut tx, unit, &row, scope.ctx.created_by()).await?;
    audit(&mut tx, &scope, Subject::Job(id), event, now).await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok((StatusCode::CREATED, Json(sequence_body(row)?)))
}
enum SequenceChange {
    Edit(UpdateSequence),
    Activate,
    Archive,
}

async fn change_sequence(
    state: &AppState,
    scope: &BusinessUnitScope,
    raw: &str,
    change: SequenceChange,
) -> Result<Json<OutreachSequence>, ApiError> {
    let unit = scope.business_unit.id;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let (mut row, job) = load_sequence(&mut tx, unit, raw, true).await?;
    let sequence_id = row.id;
    let job_id = row.job;
    let now = state.clock.now();
    let event = match change {
        SequenceChange::Edit(request) if row.status != SequenceStatus::Archived => {
            let mut fields = Vec::new();
            if let Some(name) = request.name {
                let name = name.ok_or_else(|| invalid("/name"))?;
                row.name = name.trim().to_owned();
                fields.push("name");
            }
            if let Some(locale) = request.locale {
                let locale = locale.ok_or_else(|| invalid("/locale"))?;
                row.locale = NoticeLocale::from(locale).as_str().to_owned();
                fields.push("locale");
            }
            if let Some(steps) = request.steps {
                let steps = steps.ok_or_else(|| invalid("/steps"))?;
                row.steps = steps;
                fields.push("steps");
            }
            AuditEvent::OutreachSequenceUpdated {
                sequence_id,
                job_id,
                fields,
            }
        }
        SequenceChange::Activate if row.status == SequenceStatus::Draft => {
            if !jobs::accepts_applications(&job) {
                return Err(ApiError::JobStateConflict { status: job.status });
            }
            row.status = SequenceStatus::Active;
            AuditEvent::OutreachSequenceActivated {
                sequence_id,
                job_id,
                fields: vec!["status"],
            }
        }
        SequenceChange::Archive if row.status == SequenceStatus::Active => {
            row.status = SequenceStatus::Archived;
            AuditEvent::OutreachSequenceArchived {
                sequence_id,
                job_id,
                fields: vec!["status"],
            }
        }
        _ => return Err(ApiError::OutreachSequenceState),
    };
    row.updated_at = now;
    if row.status != SequenceStatus::Archived {
        validate_sequence(
            &mut row,
            &job,
            state.auth.public_origin.as_deref().unwrap_or_default(),
        )?;
    }
    outreach::save_sequence(&mut tx, unit, &row).await?;
    audit(&mut tx, scope, Subject::Job(job_id), event, now).await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok(Json(sequence_body(row)?))
}

/// Edit a draft or active sequence. Requires outreach.manage.
#[utoipa::path(
    patch, path = "/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}", tag = "outreach", operation_id = "updateOutreachSequence",
    params(("business_unit_id" = String, Path, format = "uuid"), ("sequence_id" = String, Path, format = "uuid")),
    request_body = UpdateSequence,
    responses(
        (status = 200, description = "Edit a draft or active sequence.", body = OutreachSequence),

        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside this unit or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "The requested change conflicts with the current state.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    )
)]
pub async fn update_sequence(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,

    ApiJson(request): ApiJson<UpdateSequence>,
) -> Result<Json<OutreachSequence>, ApiError> {
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::OutreachManage)?;
    change_sequence(&state, &scope, &raw, SequenceChange::Edit(request)).await
}

/// Activate a draft for an open job. Requires outreach.manage.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}/activate", tag = "outreach", operation_id = "activateOutreachSequence",
    params(("business_unit_id" = String, Path, format = "uuid"), ("sequence_id" = String, Path, format = "uuid")),

    responses(
        (status = 200, description = "Activate a draft for an open job.", body = OutreachSequence),

        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside this unit or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "The requested change conflicts with the current state.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    )
)]
pub async fn activate_sequence(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<Json<OutreachSequence>, ApiError> {
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::OutreachManage)?;
    change_sequence(&state, &scope, &raw, SequenceChange::Activate).await
}

/// Archive an active sequence. Requires outreach.manage.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}/archive", tag = "outreach", operation_id = "archiveOutreachSequence",
    params(("business_unit_id" = String, Path, format = "uuid"), ("sequence_id" = String, Path, format = "uuid")),

    responses(
        (status = 200, description = "Archive an active sequence.", body = OutreachSequence),

        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside this unit or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "The requested change conflicts with the current state.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    )
)]
pub async fn archive_sequence(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<Json<OutreachSequence>, ApiError> {
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::OutreachManage)?;
    change_sequence(&state, &scope, &raw, SequenceChange::Archive).await
}

/// Render a preview with example links. Requires outreach.read and candidates.pii.read.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/outreach-sequences/{sequence_id}/preview", tag = "outreach", operation_id = "previewOutreachSequence",
    params(("business_unit_id" = String, Path, format = "uuid"), ("sequence_id" = String, Path, format = "uuid")),
    request_body = PreviewSequence,
    responses(
        (status = 200, description = "Render a preview with example links.", body = SequencePreview),

        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside this unit or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    )
)]
pub async fn preview_sequence(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,

    ApiJson(request): ApiJson<PreviewSequence>,
) -> Result<Json<SequencePreview>, ApiError> {
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::OutreachRead)?;
    scope
        .ctx
        .require_in(unit, UnitPermission::CandidatesPiiRead)?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let (sequence, job) = load_sequence(&mut tx, unit, &raw, false).await?;
    let prospect = outreach::prospect(&mut tx, unit, JobProspectId::from_uuid(request.prospect_id))
        .await?
        .filter(|row| row.job == sequence.job)
        .ok_or(ApiError::NotFound)?;
    let candidate = repo::candidates::get(&mut tx, unit, prospect.candidate)
        .await?
        .ok_or(ApiError::NotFound)?;
    let mask = masker(&state, &scope);
    if !sees_facts(&mask) {
        return Err(ApiError::NotFound);
    }
    let profile = outreach::profile(&mut tx, unit, candidate.id)
        .await?
        .map(|p| p.facts)
        .unwrap_or_default();
    let sender = repo::users::get(&mut tx, scope.ctx.responsible_user())
        .await?
        .ok_or(ApiError::NotFound)?;
    let skill = profile
        .skills
        .iter()
        .find(|skill| {
            job.content
                .requirements
                .criteria
                .iter()
                .any(|criterion| criterion.name.to_lowercase() == skill.to_lowercase())
        })
        .or_else(|| profile.skills.first());
    let facts = ats_core::outreach::render::Facts {
        full_name: candidate.full_name.as_deref().unwrap_or_default(),
        current_company: profile.current_company.as_deref().unwrap_or_default(),
        current_title: profile.current_title.as_deref().unwrap_or_default(),
        headline: profile.headline.as_deref().unwrap_or_default(),
        skill: skill.map(String::as_str).unwrap_or_default(),
        job_title: &job.content.title,
        organization_name: &scope.business_unit.name,
        sender_name: &sender.display_name,
    };
    let pack = ats_core::country_packs::outreach::recipient_pack(
        candidate.country,
        job.content.location.country,
    );
    let portal_url;
    let contact = if let Some(email) = scope.business_unit.privacy_contact_email.as_deref() {
        email
    } else {
        let organization = repo::organizations::current(&mut tx)
            .await?
            .ok_or(ApiError::NotFound)?;
        let origin = state.auth.public_origin.as_deref().ok_or_else(|| {
            ApiError::service_unavailable("PUBLIC_ORIGIN is required for the privacy portal")
        })?;
        portal_url = format!(
            "{}{}",
            origin,
            ats_core::portal::portal_path(&organization.slug)
        );
        &portal_url
    };
    let locale = NoticeLocale::parse(&sequence.locale)
        .ok_or_else(|| ApiError::internal("Unknown sequence locale"))?;
    let mut steps = Vec::with_capacity(sequence.steps.len());
    for step in sequence.steps {
        let mut facts_used = Vec::new();
        let mut missing_facts = Vec::new();
        let mut fill = |text: &str| {
            let rendered = ats_core::outreach::render::render(text, &facts)
                .ok_or_else(|| invalid("/steps"))?;
            facts_used.extend(rendered.facts_used);
            missing_facts.extend(rendered.missing_facts);
            Ok::<_, ApiError>(rendered.text)
        };
        let subject = step
            .subject
            .as_deref()
            .map(&mut fill)
            .transpose()?
            .flatten();
        let mut body = step.body.as_deref().map(&mut fill).transpose()?.flatten();
        let whatsapp_parameters = step
            .whatsapp_template
            .into_iter()
            .flat_map(|template| template.parameters)
            .map(|parameter| fill(&parameter))
            .collect::<Result<_, _>>()?;
        if let Some(text) = &mut body {
            let footer = pack.footer(locale, step.channel == Channel::Sms);
            let source = pack.source(locale, profile.source_label.as_deref());
            text.push_str("\n\n");
            for part in footer.split_inclusive('}') {
                if let Some((literal, name)) = part.split_once('{') {
                    text.push_str(literal);
                    text.push_str(match name {
                        "organization_name}" => facts.organization_name,
                        "job_title}" => facts.job_title,
                        "source_label}" => source,
                        "privacy_contact}" => contact,
                        "notice_link}" => "https://example.invalid/notice",
                        "opt_out_link}" => "https://example.invalid/stop",
                        _ => return Err(ApiError::internal("Invalid outreach footer")),
                    });
                } else {
                    text.push_str(part);
                }
            }
        }
        let footer_included = body.is_some();
        steps.push(PreviewStep {
            step_id: step.id.as_uuid(),
            channel: step.channel,
            subject,
            body,
            whatsapp_parameters,
            facts_used,
            missing_facts,
            footer_included,
        });
    }
    Ok(Json(SequencePreview { steps }))
}

use crate::enrollment_contract::{
    EnrollRequest, EnrollmentCheck, EnrollmentConflict, EnrollmentEndReasonResponse,
    EnrollmentMissingFacts, MessageOutcomeCodeResponse, OutreachEnrollment, OutreachEnrollmentList,
    OutreachTimelineEntry,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnrollmentQuery {
    pub sequence_id: OutreachSequenceId,
}

fn require_enrollment_access(scope: &BusinessUnitScope) -> Result<(), ApiError> {
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::OutreachManage)?;
    scope
        .ctx
        .require_in(unit, UnitPermission::CandidatesPiiRead)?;
    Ok(())
}

/// Check enrollment availability. Requires outreach.manage and candidates.pii.read.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/prospects/{prospect_id}/enrollment-check", tag = "outreach", operation_id = "enrollmentCheck",
    params(("business_unit_id" = String, Path, format = "uuid"), ("prospect_id" = String, Path, format = "uuid"), ("sequence_id" = String, Query, format = "uuid")),
    responses(
        (status = 200, description = "Check enrollment availability. Requires outreach.manage and candidates.pii.read.", body = EnrollmentCheck),
        (status = 400, description = "Malformed query.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Resource not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    )
)]
pub async fn enrollment_check(
    scope: BusinessUnitScope,
    Path((_, _id)): Path<(String, String)>,
    Query(_query): Query<EnrollmentQuery>,
) -> Result<Json<EnrollmentCheck>, ApiError> {
    require_enrollment_access(&scope)?;
    Err(ApiError::NotFound)
}

/// Enroll a prospect. Requires outreach.manage, candidates.pii.read and a user session.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/prospects/{prospect_id}/enrollments", tag = "outreach", operation_id = "enrollProspect",
    params(("business_unit_id" = String, Path, format = "uuid"), ("prospect_id" = String, Path, format = "uuid")),
    request_body = EnrollRequest,
    responses(
        (status = 201, description = "Enroll a prospect. Requires outreach.manage, candidates.pii.read and a user session.", body = OutreachEnrollment),
        (status = 400, description = "Malformed JSON.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Resource not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "outreach-recipient-unavailable, outreach-enrollment-active, outreach-sequence-state, job-state-conflict or outreach-sending-disabled.", body = EnrollmentConflict, content_type = "application/problem+json"),
        (status = 410, description = "candidate-anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 413, description = "Payload too large.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 415, description = "Unsupported media type.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "outreach-missing-fact or validation-failed.", body = EnrollmentMissingFacts, content_type = "application/problem+json"),
        (status = 503, description = "Service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    )
)]
pub async fn enroll(
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
    ApiJson(_request): ApiJson<EnrollRequest>,
) -> Result<(StatusCode, Json<OutreachEnrollment>), ApiError> {
    require_enrollment_access(&scope)?;
    scope.ctx.require_user_session()?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    outreach::prospect(
        &mut tx,
        scope.business_unit.id,
        JobProspectId::from_uuid(parse_id(&raw)?),
    )
    .await?
    .ok_or(ApiError::NotFound)?;
    tx.commit().await?;
    Err(ApiError::OutreachSendingDisabled)
}

/// Cancel an active enrollment. Requires outreach.manage and a user session.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/outreach-enrollments/{enrollment_id}/cancel", tag = "outreach", operation_id = "cancelEnrollment",
    params(("business_unit_id" = String, Path, format = "uuid"), ("enrollment_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Cancel an active enrollment. Requires outreach.manage and a user session.", body = OutreachEnrollment),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Resource not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "The enrollment has already ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    )
)]
pub async fn cancel_enrollment(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<Json<OutreachEnrollment>, ApiError> {
    scope
        .ctx
        .require_in(scope.business_unit.id, UnitPermission::OutreachManage)?;
    scope.ctx.require_user_session()?;
    let unit = scope.business_unit.id;
    let id = ats_core::ids::OutreachEnrollmentId::from_uuid(parse_id(&raw)?);
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let candidate = outreach::enrollment_candidate(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    let locked = repo::candidates::get_for_update(&mut tx, unit, candidate)
        .await?
        .ok_or(ApiError::NotFound)?;
    let ended = ApiError::Conflict {
        detail: "The enrollment has already ended.",
    };
    // Erasure ends the enrollment under this same lock. Check stored state before
    // the guards that apply only to active writes, then recheck stops under B5.
    if !outreach::enrollment_is_active(&mut tx, unit, candidate, id).await? {
        return Err(ended);
    }
    if locked.is_anonymized() {
        return Err(ApiError::CandidateAnonymized);
    }
    let key = state
        .screening_hash_key
        .as_ref()
        .ok_or(ats_core::db::DbError::MissingScreeningKey)?;
    outreach::lock_lifecycle(
        &mut tx,
        unit,
        candidate,
        Some(key),
        &[(locked.email.as_deref(), locked.phone.as_deref())],
        outreach::LifecycleRows::Active,
    )
    .await?;
    let current = outreach::enrollments(
        &mut tx,
        unit,
        EnrollmentRead::One(id),
        state.screening_hash_key.as_ref(),
    )
    .await?
    .pop()
    .ok_or(ApiError::NotFound)?;
    let now = state.clock.now();
    if current.status != ats_core::outreach::EnrollmentStatus::Active
        || !outreach::cancel_enrollment(&mut tx, unit, id, now).await?
    {
        return Err(ended);
    }
    audit(
        &mut tx,
        &scope,
        Subject::Candidate(candidate),
        AuditEvent::OutreachStatusChanged {
            enrollment_id: id,
            end_reason: ats_core::outreach::EndReason::Cancelled,
        },
        now,
    )
    .await?;
    audit(
        &mut tx,
        &scope,
        Subject::Candidate(candidate),
        AuditEvent::OutreachCancelled { enrollment_id: id },
        now,
    )
    .await?;
    let row = outreach::enrollments(
        &mut tx,
        unit,
        EnrollmentRead::One(id),
        state.screening_hash_key.as_ref(),
    )
    .await?
    .pop()
    .ok_or(ApiError::NotFound)?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok(Json(enrollment_response(&state, &scope, row)))
}

/// Read an enrollment and its timeline. Requires outreach.read.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/outreach-enrollments/{enrollment_id}", tag = "outreach", operation_id = "getEnrollment",
    params(("business_unit_id" = String, Path, format = "uuid"), ("enrollment_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Read an enrollment and its timeline. Requires outreach.read.", body = OutreachEnrollment),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Resource not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    )
)]
pub async fn get_enrollment(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<Json<OutreachEnrollment>, ApiError> {
    scope
        .ctx
        .require_in(scope.business_unit.id, UnitPermission::OutreachRead)?;
    let id = ats_core::ids::OutreachEnrollmentId::from_uuid(parse_id(&raw)?);
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let row = outreach::enrollments(
        &mut tx,
        scope.business_unit.id,
        EnrollmentRead::One(id),
        state.screening_hash_key.as_ref(),
    )
    .await?
    .pop()
    .ok_or(ApiError::NotFound)?;
    tx.commit().await?;
    Ok(Json(enrollment_response(&state, &scope, row)))
}

/// List the candidate's enrollments, newest first. Requires outreach.read.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/outreach-enrollments", tag = "outreach", operation_id = "listEnrollments",
    params(("business_unit_id" = String, Path, format = "uuid"), ("candidate_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "List the candidate's enrollments, newest first. Requires outreach.read.", body = OutreachEnrollmentList),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Resource not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    )
)]
pub async fn list_enrollments(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<Json<OutreachEnrollmentList>, ApiError> {
    scope
        .ctx
        .require_in(scope.business_unit.id, UnitPermission::OutreachRead)?;
    let candidate = CandidateId::from_uuid(parse_id(&raw)?);
    let unit = scope.business_unit.id;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    repo::candidates::get(&mut tx, unit, candidate)
        .await?
        .ok_or(ApiError::NotFound)?;
    let items = outreach::enrollments(
        &mut tx,
        unit,
        EnrollmentRead::History(candidate),
        state.screening_hash_key.as_ref(),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(OutreachEnrollmentList {
        items: items
            .into_iter()
            .map(|row| enrollment_response(&state, &scope, row))
            .collect(),
    }))
}

fn enrollment_response(
    state: &AppState,
    scope: &BusinessUnitScope,
    row: ats_core::outreach::OutreachEnrollment,
) -> OutreachEnrollment {
    use ats_core::outreach::{EndReason, MessageStatus, OutcomeCode};

    let scoped = !matches!(scope.ctx.visible_business_units(), BusinessUnitFilter::All);
    let visible = sees_facts(&masker(state, scope));
    let end_reason = if scoped && row.end_reason == Some(EndReason::OptedOutElsewhere) {
        Some(EnrollmentEndReasonResponse::RecipientUnavailable)
    } else {
        row.end_reason.map(Into::into)
    };
    let timeline = row
        .timeline
        .into_iter()
        .map(|message| {
            let hidden = scoped && message.outcome_code == Some(OutcomeCode::OptedOutElsewhere);
            OutreachTimelineEntry {
                id: message.id,
                direction: message.direction,
                sender_differs: message.sender_differs,
                step_index: message.step_index,
                channel: message.channel,
                status: if hidden {
                    MessageStatus::Cancelled
                } else {
                    message.status
                },
                outcome_code: if hidden {
                    Some(MessageOutcomeCodeResponse::RecipientUnavailable)
                } else {
                    message.outcome_code.map(Into::into)
                },
                earliest_at: message.earliest_at,
                send_at: message.send_at,
                sent_at: message.sent_at,
                received_at: message.received_at,
                subject: message.subject.filter(|_| visible),
                body: message.body.filter(|_| visible),
                facts_used: message.facts_used.filter(|_| visible),
            }
        })
        .collect();
    OutreachEnrollment {
        id: row.id,
        prospect_id: row.prospect_id,
        candidate_id: row.candidate_id,
        job_id: row.job_id,
        sequence: row.sequence,
        status: row.status,
        end_reason,
        reply_channel: row.reply_channel,
        replied_at: row.replied_at,
        recipient_timezone: row.recipient_timezone,
        recipient_country: row.recipient_country,
        sender: row.sender,
        enrolled_at: row.enrolled_at,
        ended_at: row.ended_at,
        timeline,
    }
}
