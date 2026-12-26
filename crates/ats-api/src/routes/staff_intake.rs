//! What staff read about Fast Apply (career-site-and-fast-apply §§5.12, 7.6, 7.9). Every PII
//! member passes through the build's PII masker.

use std::collections::HashMap;
use std::time::Duration;

use ats_core::auth::permissions::{OrgPermission, UnitPermission};
use ats_core::candidates::identity::Digest;
use ats_core::extensions::pii::PiiField;
use ats_core::fast_apply::staff;
use ats_core::ids::{CandidateDocumentId, CandidateId, JobId};
use ats_core::privacy::audit::{AuditEvent, NewAuditEntry, Subject, TraceId};
use ats_core::repo;
use ats_core::repo::candidates::{HolderKeys, KeyHolder};
use ats_core::resumes::staff as resumes;
use ats_core::tenancy::TenantTx;
use axum::extract::{Path, State};
use axum::response::IntoResponse;
use axum::{Extension, Json};
use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{AuthContext, BusinessUnitScope};
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::fast_apply_contract::{
    ApplicationDuplicateHint, ApplicationIntake, ApplicationIntakeSubmission, ApplicationReferral,
    ApplicationReferrer, CandidateDocumentDownload, CandidateDocumentItem, CandidateDocumentList,
    ConfirmationEmailUsage, IntakeKnockout, IntakeSubmittedContact, JobIntakeDrop, JobIntakeDrops,
    RequestedJobReference, UpdateConfirmationEmails,
};
use crate::request_id::RequestId;
use crate::resume_matching_contract::SenderAuthentication;
use crate::routes::auth::trace_id;
use crate::routes::files::StorageNotConfigured;
use crate::routes::masking::PersonMasker;
use crate::routes::privacy_requests::no_store;

/// How long a document link reads the object.
const DOCUMENT_LINK: Duration = Duration::from_secs(5 * 60);

const CEILINGS: std::ops::RangeInclusive<u32> = 100..=100_000;

fn decode<T: DeserializeOwned>(value: Value) -> Result<T, ApiError> {
    serde_json::from_value(value).map_err(|_| ApiError::internal("invalid stored intake value"))
}

fn json_column<T: DeserializeOwned>(text: &str) -> Result<T, ApiError> {
    serde_json::from_str(text).map_err(|_| ApiError::internal("invalid stored intake value"))
}

fn path_id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|_| ApiError::NotFound)
}

async fn usage(tx: &mut TenantTx, now: Timestamp) -> Result<ConfirmationEmailUsage, ApiError> {
    let usage = staff::email_usage(tx, now).await?;
    Ok(ConfirmationEmailUsage {
        day: now.to_string().chars().take(10).collect(),
        daily_ceiling: u32::try_from(usage.daily_ceiling)
            .map_err(|_| ApiError::internal("invalid confirmation email ceiling"))?,
        sent: u64::try_from(usage.sent)
            .map_err(|_| ApiError::internal("invalid confirmation email count"))?,
        reached_at: usage.reached_at.map(|at| at.to_string()),
    })
}

/// Today's confirmation emails against the organization's daily ceiling.
///
/// Requires `privacy.read`.
#[utoipa::path(
    get, path = "/v1/privacy/confirmation-emails", tag = "privacy",
    operation_id = "getConfirmationEmails",
    responses(
        (status = 200, description = "Success.", body = ConfirmationEmailUsage),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_confirmation_emails(
    State(state): State<AppState>,
    ctx: AuthContext,
) -> Result<Json<ConfirmationEmailUsage>, ApiError> {
    ctx.require(OrgPermission::PrivacyRead)?;
    let mut tx = ctx.tenant_tx().await?;
    let body = usage(&mut tx, state.clock.now()).await?;
    tx.commit().await?;
    Ok(Json(body))
}

/// Change the daily confirmation email ceiling, from 100 to 100,000.
///
/// Requires `privacy.manage`.
#[utoipa::path(
    put, path = "/v1/privacy/confirmation-emails", tag = "privacy",
    operation_id = "updateConfirmationEmails",
    request_body = UpdateConfirmationEmails,
    responses(
        (status = 200, description = "Success.", body = ConfirmationEmailUsage),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn update_confirmation_emails(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ctx: AuthContext,
    ApiJson(body): ApiJson<UpdateConfirmationEmails>,
) -> Result<Json<ConfirmationEmailUsage>, ApiError> {
    ctx.require(OrgPermission::PrivacyManage)?;
    let ceiling = i32::try_from(body.daily_ceiling)
        .ok()
        .filter(|_| CEILINGS.contains(&body.daily_ceiling))
        .ok_or_else(|| {
            ApiError::Validation(vec![FieldError::new(
                "/daily_ceiling",
                "Use a ceiling from 100 to 100,000.",
            )])
        })?;
    let now = state.clock.now();
    let mut tx = ctx.guarded_tx(state.lock_timeout).await?;
    // One writer of the ceiling at a time, so the audit's previous value is the real one.
    repo::organizations::lock(&mut tx).await?;
    let previous = staff::email_ceiling(&mut tx).await?;
    if previous != ceiling {
        staff::set_email_ceiling(&mut tx, ceiling).await?;
        repo::audit_logs::append(
            &mut tx,
            &NewAuditEntry {
                business_unit_id: None,
                actor: ctx.actor(),
                subject: Subject::Organization(ctx.organization_id),
                event: AuditEvent::ConfirmationEmailCeilingChanged {
                    previous: i64::from(previous),
                    ceiling: i64::from(ceiling),
                },
                trace_id: TraceId::parse(trace_id(&request_id)),
                occurred_at: now,
            },
        )
        .await?;
    }
    let body = usage(&mut tx, now).await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok(Json(body))
}

/// How many submissions to a job were dropped, and whether today's email ceiling was reached.
///
/// Requires `applications.read`.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/intake-drops", tag = "fast-apply",
    operation_id = "getJobIntakeDrops",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Success.", body = JobIntakeDrops),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_job_intake_drops(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw_job)): Path<(String, String)>,
) -> Result<Json<JobIntakeDrops>, ApiError> {
    let job = JobId::from_uuid(path_id(&raw_job)?);
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::ApplicationsRead)?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let drops = staff::intake_drops(&mut tx, unit, job)
        .await?
        .ok_or(ApiError::NotFound)?;
    let reached_at = staff::email_usage(&mut tx, state.clock.now())
        .await?
        .reached_at;
    tx.commit().await?;
    let items = drops
        .into_iter()
        .map(|drop| {
            Ok(JobIntakeDrop {
                reason: decode(json!(drop.reason.as_str()))?,
                dropped_count: u64::try_from(drop.dropped_count)
                    .map_err(|_| ApiError::internal("invalid drop count"))?,
                last_dropped_at: drop.last_dropped_at.to_string(),
            })
        })
        .collect::<Result<_, ApiError>>()?;
    Ok(Json(JobIntakeDrops {
        items,
        confirmation_email_ceiling_reached_at: reached_at.map(|at| at.to_string()),
    }))
}

pub(crate) fn masker<'a>(state: &'a AppState, scope: &'a BusinessUnitScope) -> PersonMasker<'a> {
    PersonMasker {
        masker: state.extensions.pii_masker.as_ref(),
        viewer: scope.ctx.viewer(),
        business_unit: scope.business_unit.id,
    }
}

/// A document holds everything about its person, so only a viewer who sees their contact
/// details sees its name or opens it.
pub(crate) fn sees_documents(masker: &PersonMasker<'_>) -> bool {
    masker.reveals(PiiField::Email) && masker.reveals(PiiField::Phone)
}

/// The candidate of the unit, then the permission, as every candidate route answers.
async fn candidate(
    tx: &mut TenantTx,
    scope: &BusinessUnitScope,
    raw: &str,
) -> Result<repo::candidates::Candidate, ApiError> {
    let id = CandidateId::from_uuid(path_id(raw)?);
    let candidate = repo::candidates::get(tx, scope.business_unit.id, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    scope
        .ctx
        .require_in(scope.business_unit.id, UnitPermission::CandidatesRead)?;
    Ok(candidate)
}

/// Whether the caller may read the job a mailed-in document asks for.
pub(crate) fn reads_jobs(scope: &BusinessUnitScope) -> bool {
    scope
        .ctx
        .require_in(scope.business_unit.id, UnitPermission::JobsRead)
        .is_ok()
}

/// A document as the viewer sees it. `can_download` answers as the download route does.
pub(crate) fn document_item(
    document: resumes::Document,
    named: bool,
    reads_jobs: bool,
) -> Result<CandidateDocumentItem, ApiError> {
    Ok(CandidateDocumentItem {
        id: document.id.as_uuid(),
        kind: decode(json!(document.kind.as_str()))?,
        content_kind: decode(json!(document.content_kind.as_str()))?,
        size_bytes: u64::try_from(document.size_bytes)
            .map_err(|_| ApiError::internal("invalid document size"))?,
        file_name: document.file_name.filter(|_| named),
        can_download: named,
        application_id: document.application_id,
        submission_id: document.submission_id,
        channel: decode(json!(document.channel.as_str()))?,
        review_status: decode(json!(document.review_status.as_str()))?,
        sender_authentication: document
            .sender_authentication
            .as_deref()
            .map(json_column::<SenderAuthentication>)
            .transpose()?
            .map(|sender| SenderAuthentication {
                header_from_domain: sender.header_from_domain.filter(|_| named),
                ..sender
            }),
        posted_by: document.posted_by.as_deref().map(json_column).transpose()?,
        requested_job: document.requested_job.filter(|_| reads_jobs).map(|job| {
            RequestedJobReference {
                id: job.id,
                title: job.title,
            }
        }),
        created_at: document.created_at.to_string(),
    })
}

/// A candidate's documents, newest first.
///
/// Requires `candidates.read`.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents", tag = "candidates",
    operation_id = "listCandidateDocuments",
    params(("business_unit_id" = String, Path, format = "uuid"), ("candidate_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Success.", body = CandidateDocumentList),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_candidate_documents(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw_candidate)): Path<(String, String)>,
) -> Result<impl IntoResponse, ApiError> {
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let candidate = candidate(&mut tx, &scope, &raw_candidate).await?;
    let documents = resumes::documents(&mut tx, scope.business_unit.id, candidate.id).await?;
    tx.commit().await?;
    let named = sees_documents(&masker(&state, &scope));
    let items = documents
        .into_iter()
        .map(|document| document_item(document, named, reads_jobs(&scope)))
        .collect::<Result<_, ApiError>>()?;
    Ok(no_store(CandidateDocumentList { items }))
}

/// A signed URL that reads one document for 5 minutes.
///
/// Requires `candidates.read`, and a viewer who is not masked.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents/{document_id}/download", tag = "candidates",
    operation_id = "downloadCandidateDocument",
    params(("business_unit_id" = String, Path, format = "uuid"), ("candidate_id" = String, Path, format = "uuid"), ("document_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "A signed URL valid for 5 minutes.", body = CandidateDocumentDownload),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: object storage is not configured.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn download_candidate_document(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_candidate, raw_document)): Path<(String, String, String)>,
) -> Result<impl IntoResponse, ApiError> {
    let unit = scope.business_unit.id;
    let mut tx = scope.ctx.tenant_tx().await?;
    // Shared, so an erasure cannot remove the document between this read and its audit row.
    let id = CandidateId::from_uuid(path_id(&raw_candidate)?);
    let candidate = repo::candidates::get_for_share(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    scope.ctx.require_in(unit, UnitPermission::CandidatesRead)?;
    if candidate.is_anonymized() {
        return Err(ApiError::CandidateAnonymized);
    }
    if !sees_documents(&masker(&state, &scope)) {
        return Err(ApiError::Forbidden);
    }
    let document = CandidateDocumentId::from_uuid(path_id(&raw_document)?);
    let key = staff::document_object(&mut tx, unit, candidate.id, document)
        .await?
        .ok_or(ApiError::NotFound)?;
    let store = state
        .storage
        .as_ref()
        .ok_or_else(|| ApiError::service_unavailable(StorageNotConfigured))?
        .store();
    let signed = store.signed_download_url(&key, DOCUMENT_LINK).await?;
    repo::audit_logs::append(
        &mut tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor: scope.ctx.actor(),
            subject: Subject::Candidate(candidate.id),
            event: AuditEvent::CandidateDocumentDownloaded {
                document_id: document.as_uuid(),
            },
            trace_id: TraceId::parse(trace_id(&request_id)),
            occurred_at: state.clock.now(),
        },
    )
    .await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok(no_store(CandidateDocumentDownload {
        url: signed.url,
        expires_at: signed.expires_at.to_string(),
    }))
}

/// Whether the viewer sees this field of a person exactly as it is.
fn unmasked(masker: &PersonMasker<'_>, field: PiiField) -> bool {
    // A probe of several words: a masked name is shortened, not hidden.
    const PROBE: &str = "Ada King Lovelace";
    masker
        .masker
        .mask(masker.viewer, masker.business_unit, field, PROBE)
        .into_option()
        .as_deref()
        == Some(PROBE)
}

fn mismatch_field(name: &str) -> Option<PiiField> {
    Some(match name {
        "full_name" => PiiField::FullName,
        "email" => PiiField::Email,
        "phone" => PiiField::Phone,
        "linkedin_url" => PiiField::ProfileUrl,
        "tax_id" => PiiField::PersonalTaxId,
        _ => return None,
    })
}

/// The keys of `submission` this viewer sees, other than its contact key, by which another
/// candidate of the unit is hinted at.
fn hint_keys<'a>(
    masker: &PersonMasker<'_>,
    owner: CandidateId,
    submission: &staff::Submission,
    contact: &'a IntakeSubmittedContact,
) -> HolderKeys<'a> {
    HolderKeys {
        except: owner,
        phone: contact
            .phone
            .as_deref()
            .filter(|_| submission.contact_key_kind == "email"),
        tax_id_digest: submission
            .tax_id
            .as_ref()
            .filter(|_| unmasked(masker, PiiField::PersonalTaxId))
            .and_then(|(_, digest)| Digest::from_bytes(digest)),
        linkedin_url: contact.linkedin_url.as_deref(),
    }
}

/// The holders of one submission's keys, each candidate once, with all the keys it holds.
fn hints(holders: Vec<KeyHolder>) -> Result<Vec<ApplicationDuplicateHint>, ApiError> {
    let mut hints: Vec<ApplicationDuplicateHint> = Vec::new();
    for holder in holders {
        let key = decode(json!(holder.key.as_str()))?;
        let candidate_id = holder.candidate_id.as_uuid();
        match hints
            .iter_mut()
            .find(|hint| hint.candidate_id == candidate_id)
        {
            Some(hint) => hint.keys.push(key),
            None => hints.push(ApplicationDuplicateHint {
                candidate_id,
                keys: vec![key],
            }),
        }
    }
    Ok(hints)
}

/// The submitted contact as this viewer sees it.
fn submitted_contact(
    masker: &PersonMasker<'_>,
    submission: &staff::Submission,
) -> Result<IntakeSubmittedContact, ApiError> {
    let show = |field, value: Option<String>| value.filter(|_| unmasked(masker, field));
    let stored: ats_core::fast_apply::SubmittedContact =
        json_column(&submission.submitted_contact)?;
    Ok(IntakeSubmittedContact {
        full_name: masker
            .field(
                PiiField::FullName,
                "full_name",
                &stored.full_name,
                &mut Vec::new(),
            )
            .unwrap_or_default(),
        email: show(PiiField::Email, stored.email),
        // The country is the phone's.
        country_code: show(PiiField::Phone, stored.country_code),
        phone: show(PiiField::Phone, stored.phone),
        linkedin_url: show(PiiField::ProfileUrl, stored.linkedin_url),
    })
}

/// The intake of each of `applications` that has submissions, for this viewer, read in sets.
pub(crate) async fn application_intakes(
    tx: &mut TenantTx,
    state: &AppState,
    scope: &BusinessUnitScope,
    applications: &[Uuid],
) -> Result<HashMap<Uuid, ApplicationIntake>, ApiError> {
    let unit = scope.business_unit.id;
    let intakes: Vec<_> = staff::application_intakes(tx, unit, applications)
        .await?
        .into_iter()
        .collect();
    let masker = masker(state, scope);
    // In the order of the submissions of `intakes`, as the hints and the answer below read them.
    let mut contacts = Vec::new();
    for (_, intake) in &intakes {
        for submission in &intake.submissions {
            contacts.push(submitted_contact(&masker, submission)?);
        }
    }
    let holders = if scope
        .ctx
        .require_in(unit, UnitPermission::CandidatesRead)
        .is_ok()
    {
        let submissions = intakes.iter().flat_map(|(_, intake)| {
            intake
                .submissions
                .iter()
                .map(|submission| (intake.candidate_id, submission))
        });
        let keys: Vec<_> = submissions
            .zip(&contacts)
            .map(|((owner, submission), contact)| hint_keys(&masker, owner, submission, contact))
            .collect();
        repo::candidates::conflicts_of(tx, unit, &keys).await?
    } else {
        Vec::new()
    };
    let mut holders = holders.into_iter();
    let mut contacts = contacts.into_iter();

    let mut answers = HashMap::with_capacity(intakes.len());
    for (application, intake) in intakes {
        let mut submissions = Vec::new();
        for (submission, contact) in intake.submissions.iter().zip(contacts.by_ref()) {
            let mismatch = submission
                .identity_mismatch
                .iter()
                .filter(|name| mismatch_field(name).is_some_and(|field| unmasked(&masker, field)))
                .map(|name| decode(json!(name)))
                .collect::<Result<_, _>>()?;
            submissions.push(ApplicationIntakeSubmission {
                id: submission.id,
                kind: decode(json!(submission.kind))?,
                created_at: submission.created_at.to_string(),
                confirmed_at: submission.confirmed_at.to_string(),
                confirmed_via: decode(json!(submission.confirmed_via))?,
                document_id: submission.document_id,
                knockout: IntakeKnockout {
                    flagged: submission.knockout_flagged,
                    answers: json_column(&submission.knockout_answers)?,
                },
                privacy_notice: json_column(&submission.privacy_notice)?,
                submitted_contact: contact,
                identity_mismatch: mismatch,
                duplicate_hints: hints(holders.next().unwrap_or_default())?,
                form_revision: submission.form_revision.clone(),
            });
        }
        let answer = ApplicationIntake {
            source: decode(json!(intake.source))?,
            source_detail: intake.source_detail,
            referral: intake.referrer.map(|referrer| ApplicationReferral {
                referrer: ApplicationReferrer {
                    id: referrer.id.as_uuid(),
                    display_name: referrer.display_name,
                },
            }),
            knockout_flagged: intake.knockout_flagged,
            submissions,
        };
        answers.insert(application, answer);
    }
    Ok(answers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ats_core::fast_apply::{DocumentContentKind, DocumentKind};
    use ats_core::ids::CandidateDocumentId;
    use ats_core::resumes::{DocumentChannel, ReviewStatus};

    #[test]
    fn the_requested_job_needs_the_permission_to_read_jobs() {
        let document = || resumes::Document {
            id: CandidateDocumentId::from_uuid(Uuid::nil()),
            kind: DocumentKind::Resume,
            content_kind: DocumentContentKind::Pdf,
            size_bytes: 1,
            file_name: None,
            application_id: None,
            submission_id: None,
            channel: DocumentChannel::InboundEmail,
            review_status: ReviewStatus::PendingReview,
            sender_authentication: None,
            posted_by: None,
            requested_job: Some(resumes::RequestedJob {
                id: Uuid::nil(),
                title: "Engineer".into(),
            }),
            created_at: jiff::Timestamp::UNIX_EPOCH,
        };
        let readable = document_item(document(), true, true).unwrap();
        assert!(readable.requested_job.is_some());
        let unreadable = document_item(document(), true, false).unwrap();
        assert!(unreadable.requested_job.is_none());
    }
}
