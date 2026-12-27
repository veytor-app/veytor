//! Staff resume upload, resume parses, and the resume document of an application (resume
//! matching spec §§7.1, 7.12). Resume text, excerpts and profiles pass through the build's PII
//! masker, and nothing here logs a file name or a byte of a file.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ats_core::auth::permissions::UnitPermission;
use ats_core::fast_apply::apply::{self, clean_file_name};
use ats_core::fast_apply::form::MAX_RESUME_BYTES;
use ats_core::fast_apply::upload::UPLOAD_WAIT;
use ats_core::fast_apply::upload::{self, Upload, UploadError};
use ats_core::ids::{ApplicationId, BusinessUnitId, CandidateId};
use ats_core::privacy::audit::{AuditEvent, NewAuditEntry, Subject, TraceId};
use ats_core::repo;
use ats_core::repo::candidates::Candidate;
use ats_core::resumes::hooks::{self, Hooks, Reparse};
use ats_core::resumes::{DocumentChannel, ReviewStatus, staff};
use ats_core::tenancy::TenantTx;
use axum::Extension;
use axum::extract::multipart::{MultipartError, MultipartRejection};
use axum::extract::{FromRequest, Multipart, Path, Request, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::BusinessUnitScope;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::fast_apply_contract::CandidateDocumentItem;
use crate::pipeline_contract::PipelineApplication;
use crate::request_id::RequestId;
use crate::resume_matching_contract::{
    CandidateResumeSummary, CreateResumeParse, ResumeAuthenticity, ResumePage, ResumeParse,
    ResumeParseList, ResumeParseSummary, ResumeUpload, ResumeUploadOptions, ResumeWarning,
    SelectResumeDocument,
};
use crate::routes::auth::trace_id;
use crate::routes::files::StorageNotConfigured;
use crate::routes::masking::PersonMasker;
use crate::routes::privacy_requests::no_store;
use crate::routes::staff_intake::{document_item, masker, reads_jobs, sees_documents};

/// The file limit and the multipart framing around it.
pub(crate) const MAX_UPLOAD_BODY_BYTES: usize = 11 * 1024 * 1024;

fn path_id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|_| ApiError::NotFound)
}

fn decode<T: DeserializeOwned>(value: Value) -> Result<T, ApiError> {
    serde_json::from_value(value).map_err(|_| ApiError::internal("invalid stored resume value"))
}

fn invalid(pointer: &str, code: &'static str, message: &'static str) -> ApiError {
    ApiError::Validation(vec![FieldError::with_code(pointer, code, message)])
}

fn not_eligible() -> ApiError {
    invalid(
        "/document_id",
        "document_id.not_eligible",
        "Choose an accepted, confirmed resume of this candidate that can be read.",
    )
}

/// The candidate of the unit under a lock, then the permission to change them.
async fn held_candidate(
    tx: &mut TenantTx,
    scope: &BusinessUnitScope,
    id: CandidateId,
) -> Result<Candidate, ApiError> {
    let candidate = repo::candidates::get_for_update(tx, scope.business_unit.id, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    if candidate.is_anonymized() {
        return Err(ApiError::CandidateAnonymized);
    }
    Ok(candidate)
}

/// The candidate's existence, then the permission, as every candidate route answers.
async fn readable(
    tx: &mut TenantTx,
    scope: &BusinessUnitScope,
    raw: &str,
    permission: UnitPermission,
) -> Result<Candidate, ApiError> {
    let id = CandidateId::from_uuid(path_id(raw)?);
    let candidate = repo::candidates::get(tx, scope.business_unit.id, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    scope.ctx.require_in(scope.business_unit.id, permission)?;
    Ok(candidate)
}

/// Exactly one `resume` part (the file) and at most one `document` part (JSON).
async fn read_parts(
    mut multipart: Multipart,
) -> Result<(Vec<u8>, Option<String>, Option<Uuid>), ApiError> {
    let failed = |error: MultipartError| {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
            ApiError::PayloadTooLarge
        } else {
            ApiError::MalformedRequest
        }
    };
    let parts = || {
        invalid(
            "",
            "multipart.parts",
            "Send one `resume` part and at most one `document` part.",
        )
    };
    let mut resume = None;
    let mut options = None;
    while let Some(field) = multipart.next_field().await.map_err(failed)? {
        match field.name() {
            Some("resume") if resume.is_none() => {
                let file_name = field.file_name().map(str::to_owned);
                let bytes: Vec<u8> = field.bytes().await.map_err(failed)?.into();
                resume = Some((bytes, file_name));
            }
            Some("document") if options.is_none() => {
                let bytes = field.bytes().await.map_err(failed)?;
                options = Some(
                    serde_json::from_slice::<ResumeUploadOptions>(&bytes).map_err(|_| {
                        invalid(
                            "/document",
                            "document.invalid",
                            "Send the document options as JSON.",
                        )
                    })?,
                );
            }
            _ => return Err(parts()),
        }
    }
    let (bytes, file_name) = resume.ok_or_else(parts)?;
    Ok((
        bytes,
        file_name,
        options.and_then(|options| options.application_id),
    ))
}

async fn owned_application(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    application: Option<Uuid>,
) -> Result<(), ApiError> {
    let Some(application) = application else {
        return Ok(());
    };
    if staff::application_candidate(tx, unit, application).await? == Some(candidate) {
        Ok(())
    } else {
        Err(invalid(
            "/document/application_id",
            "application_id.not_of_candidate",
            "Choose an application of this candidate.",
        ))
    }
}

/// Upload a resume of a candidate.
///
/// Requires `candidates.manage`. A signed-in user's upload is accepted and parsed. An API key's
/// upload waits for a person to review it, and is not parsed.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents", tag = "candidates",
    operation_id = "uploadCandidateDocument",
    params(("business_unit_id" = String, Path, format = "uuid"), ("candidate_id" = String, Path, format = "uuid")),
    request_body(content = ResumeUpload, content_type = "multipart/form-data"),
    responses(
        (status = 201, description = "Stored.", body = CandidateDocumentItem),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 413, description = "Payload too large.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 415, description = "Unsupported media type.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Unsupported-file, or an application of another candidate.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn upload_candidate_document(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_candidate)): Path<(String, String)>,
    request: Request,
) -> Result<impl IntoResponse, ApiError> {
    let unit = scope.business_unit.id;
    // Before the body is read.
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let candidate = readable(
        &mut tx,
        &scope,
        &raw_candidate,
        UnitPermission::CandidatesManage,
    )
    .await?;
    tx.commit().await?;
    if candidate.is_anonymized() {
        return Err(ApiError::CandidateAnonymized);
    }
    let multipart =
        Multipart::from_request(request, &state)
            .await
            .map_err(|error: MultipartRejection| {
                if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
                    ApiError::PayloadTooLarge
                } else {
                    ApiError::UnsupportedMediaType
                }
            })?;
    let (bytes, file_name, application) = read_parts(multipart).await?;
    if bytes.len() as u64 > MAX_RESUME_BYTES {
        return Err(ApiError::ResumeTooLarge);
    }
    let kind = apply::content_kind(&bytes).map_err(|_| ApiError::UnsupportedFile)?;
    let content_kind = apply::document_kind(kind).map_err(|_| ApiError::UnsupportedFile)?;
    let store = state
        .storage
        .as_ref()
        .ok_or_else(|| ApiError::service_unavailable(StorageNotConfigured))?
        .store();
    let queue = state.resume_queue().await?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    owned_application(&mut tx, unit, candidate.id, application).await?;
    tx.commit().await?;

    let organization = scope.ctx.organization_id;
    let Some(permit) = state
        .upload_admission
        .acquire_staff(organization, UPLOAD_WAIT)
        .await
    else {
        return Err(ApiError::service_unavailable("the upload limit is full"));
    };
    let pool = state.pool.clone();
    let clock = Arc::clone(&state.clock);
    // The task owns the permit: a client that goes away does not free the place before the
    // write ends (ADR 0014 A5).
    let staged = tokio::spawn(async move {
        let _permit = permit;
        let upload = Upload {
            organization,
            business_unit_id: unit,
            bytes: &bytes,
            kind,
        };
        upload::stage(&pool, store.as_ref(), &upload, clock.as_ref()).await
    })
    .await
    .map_err(|_| ApiError::service_unavailable("the upload did not finish"))?
    .map_err(|error| match error {
        UploadError::Db(error) => ApiError::from(error),
        UploadError::Storage(error) => ApiError::from(error),
    })?;

    let (channel, review_status) = if scope.ctx.require_user_session().is_ok() {
        (DocumentChannel::StaffUpload, ReviewStatus::Accepted)
    } else {
        (DocumentChannel::ApiUpload, ReviewStatus::PendingReview)
    };
    let file_name = file_name.as_deref().and_then(clean_file_name);
    let now = state.clock.now();
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let candidate = held_candidate(&mut tx, &scope, candidate.id).await?;
    owned_application(&mut tx, unit, candidate.id, application).await?;
    let document = staff::add_document(
        &mut tx,
        Hooks {
            keys: &state.digest_keys,
            queue,
        },
        &staff::NewDocument {
            unit,
            candidate: candidate.id,
            application,
            channel,
            review_status,
            sender_key_digest: None,
            orphan_id: staged.orphan_id,
            object_key: &staged.object_key,
            content_kind,
            size_bytes: i64::try_from(staged.object.size_bytes)
                .map_err(|_| ApiError::internal("invalid document size"))?,
            sha256: &staged.object.sha256,
            file_name: file_name.as_deref(),
        },
        now,
    )
    .await
    .map_err(|error| match error {
        staff::UploadError::Lost => ApiError::service_unavailable("the upload was swept"),
        staff::UploadError::Db(error) => error.into(),
    })?;
    // An accepted upload for an application becomes its resume document, so the card's
    // warning may change. The candidate row is held, as the event requires.
    if review_status == ReviewStatus::Accepted && application.is_some() {
        ats_core::pipeline::events::record_candidates_changed(&mut tx, unit, candidate.id).await?;
    }
    repo::audit_logs::append(
        &mut tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor: scope.ctx.actor(),
            subject: Subject::Candidate(candidate.id),
            event: AuditEvent::CandidateDocumentUploaded {
                document_id: document.id.as_uuid(),
            },
            trace_id: TraceId::parse(trace_id(&request_id)),
            occurred_at: now,
        },
    )
    .await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    let named = sees_documents(&masker(&state, &scope));
    Ok((
        StatusCode::CREATED,
        no_store(document_item(document, named, reads_jobs(&scope))?),
    ))
}

/// Choose the resume document of an application.
///
/// Requires `applications.manage` and a signed-in user: an API key gets `403`.
#[utoipa::path(
    put, path = "/v1/business-units/{business_unit_id}/applications/{application_id}/resume-document", tag = "pipeline",
    operation_id = "selectResumeDocument",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid")),
    request_body = SelectResumeDocument,
    responses(
        (status = 200, description = "Success.", body = PipelineApplication),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Not an eligible resume of the candidate.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn select_resume_document(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_application)): Path<(String, String)>,
    ApiJson(body): ApiJson<SelectResumeDocument>,
) -> Result<impl IntoResponse, ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::ApplicationsManage)?;
    let application = path_id(&raw_application)?;
    let queue = state.resume_queue().await?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let owner = staff::application_candidate(&mut tx, unit, application)
        .await?
        .ok_or(ApiError::NotFound)?;
    scope.ctx.require_user_session()?;
    let candidate = held_candidate(&mut tx, &scope, owner).await?;
    let eligible = hooks::eligible_documents(&mut tx, &state.digest_keys, &candidate).await?;
    if !eligible
        .iter()
        .any(|document| document.id == body.document_id)
    {
        return Err(not_eligible());
    }
    staff::select_document(&mut tx, unit, application, body.document_id).await?;
    Hooks {
        keys: &state.digest_keys,
        queue,
    }
    .evaluate_applications(&mut tx, unit, candidate.id)
    .await?;
    // The card's warning may change. The candidate row is held, as the event requires.
    ats_core::pipeline::events::record_candidates_changed(&mut tx, unit, candidate.id).await?;
    repo::audit_logs::append(
        &mut tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor: scope.ctx.actor(),
            subject: Subject::Candidate(candidate.id),
            event: AuditEvent::ApplicationResumeDocumentSelected {
                application_id: application,
                document_id: body.document_id,
            },
            trace_id: TraceId::parse(trace_id(&request_id)),
            occurred_at: state.clock.now(),
        },
    )
    .await?;
    let response = crate::routes::pipeline::application_body(
        &mut tx,
        &state,
        &scope,
        ApplicationId::from_uuid(application),
    )
    .await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok(no_store(response))
}

fn summary(parse: &staff::Parse) -> Result<ResumeParseSummary, ApiError> {
    let mut warning_codes = Vec::new();
    for warning in &parse.warnings {
        let code = decode(json!(warning.code.as_str()))?;
        if !warning_codes.contains(&code) {
            warning_codes.push(code);
        }
    }
    Ok(ResumeParseSummary {
        id: parse.id,
        document_id: parse.document_id,
        status: decode(json!(parse.status.as_str()))?,
        extractor: decode(json!(parse.extractor.as_str()))?,
        failure_code: parse
            .failure_code
            .map(|code| decode(json!(code.as_str())))
            .transpose()?,
        warning_codes,
        created_at: parse.created_at.to_string(),
        completed_at: parse.completed_at.map(|at| at.to_string()),
    })
}

/// The parse as this viewer may see it: a viewer who does not open the candidate's documents
/// reads no text, excerpt or profile from them.
fn detail(parse: staff::Parse, masker: &PersonMasker<'_>) -> Result<ResumeParse, ApiError> {
    let summary = summary(&parse)?;
    let sees = sees_documents(masker);
    let mut masked_fields = Vec::new();
    let mut hide = |present: bool, field: &str| {
        if present && !sees {
            masked_fields.push(field.to_owned());
        }
    };
    hide(parse.source_text.is_some(), "source_text");
    hide(
        parse.warnings.iter().any(|w| w.excerpt.is_some()),
        "authenticity.warnings.excerpt",
    );
    hide(parse.profile.is_some(), "profile");
    let warnings = parse
        .warnings
        .into_iter()
        .map(|warning| {
            Ok(ResumeWarning {
                code: decode(json!(warning.code.as_str()))?,
                page: warning.page,
                start: warning.start,
                end: warning.end,
                excerpt: warning.excerpt.filter(|_| sees),
                limits: warning
                    .limits
                    .iter()
                    .map(|limit| decode(json!(limit.as_str())))
                    .collect::<Result<_, _>>()?,
            })
        })
        .collect::<Result<_, ApiError>>()?;
    let profile = parse
        .profile
        .filter(|_| sees)
        .map(|profile| {
            serde_json::to_value(profile)
                .map_err(|_| ApiError::internal("invalid stored resume value"))
                .and_then(decode)
        })
        .transpose()?;
    Ok(ResumeParse {
        summary,
        source_text: parse.source_text.filter(|_| sees),
        pages: parse
            .pages
            .iter()
            .map(|page| ResumePage {
                page: page.page,
                start: page.start,
                end: page.end,
            })
            .collect(),
        authenticity: ResumeAuthenticity {
            warnings,
            hidden_text_removed: u32::try_from(parse.hidden_text_removed)
                .map_err(|_| ApiError::internal("invalid hidden text count"))?,
        },
        profile,
        received_on: parse.received_on,
        masked_fields,
    })
}

/// A candidate's resume parses, newest first.
///
/// Requires `candidates.read`.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/resume-parses", tag = "candidates",
    operation_id = "listResumeParses",
    params(("business_unit_id" = String, Path, format = "uuid"), ("candidate_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Success.", body = ResumeParseList),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_resume_parses(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw_candidate)): Path<(String, String)>,
) -> Result<impl IntoResponse, ApiError> {
    let unit = scope.business_unit.id;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let candidate = readable(
        &mut tx,
        &scope,
        &raw_candidate,
        UnitPermission::CandidatesRead,
    )
    .await?;
    let parses = staff::parses(&mut tx, unit, candidate.id, None, state.clock.now()).await?;
    let eligible: HashSet<Uuid> =
        hooks::eligible_documents(&mut tx, &state.digest_keys, &candidate)
            .await?
            .iter()
            .map(|document| document.id)
            .collect();
    tx.commit().await?;
    Ok(no_store(ResumeParseList {
        latest_parse_id: staff::latest_parse(&parses, &eligible),
        items: parses.iter().map(summary).collect::<Result<_, _>>()?,
    }))
}

/// One resume parse, with the text read from the document and the profile.
///
/// Requires `candidates.read`. The profile, and a photo's text and warnings, are null without
/// the AI consent they were made under.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/resume-parses/{parse_id}", tag = "candidates",
    operation_id = "getResumeParse",
    params(("business_unit_id" = String, Path, format = "uuid"), ("candidate_id" = String, Path, format = "uuid"), ("parse_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Success.", body = ResumeParse),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_resume_parse(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw_candidate, raw_parse)): Path<(String, String, String)>,
) -> Result<impl IntoResponse, ApiError> {
    let unit = scope.business_unit.id;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let candidate = readable(
        &mut tx,
        &scope,
        &raw_candidate,
        UnitPermission::CandidatesRead,
    )
    .await?;
    let parse = staff::parses(
        &mut tx,
        unit,
        candidate.id,
        Some(path_id(&raw_parse)?),
        state.clock.now(),
    )
    .await?
    .pop()
    .ok_or(ApiError::NotFound)?;
    tx.commit().await?;
    Ok(no_store(detail(parse, &masker(&state, &scope))?))
}

/// Parse a resume document again.
///
/// Requires `candidates.manage`.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/resume-parses", tag = "candidates",
    operation_id = "createResumeParse",
    params(("business_unit_id" = String, Path, format = "uuid"), ("candidate_id" = String, Path, format = "uuid")),
    request_body = CreateResumeParse,
    responses(
        (status = 202, description = "A new pending parse, or the newest one when it already waits for consent.", body = ResumeParseSummary),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "A parse of the document is pending.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "The document is not eligible.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn create_resume_parse(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw_candidate)): Path<(String, String)>,
    request_id: Option<Extension<RequestId>>,
    ApiJson(body): ApiJson<CreateResumeParse>,
) -> Result<impl IntoResponse, ApiError> {
    let unit = scope.business_unit.id;
    let queue = state.resume_queue().await?;
    let now = state.clock.now();
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let id = readable(
        &mut tx,
        &scope,
        &raw_candidate,
        UnitPermission::CandidatesManage,
    )
    .await?
    .id;
    let candidate = held_candidate(&mut tx, &scope, id).await?;
    let hooks = Hooks {
        keys: &state.digest_keys,
        queue,
    };
    let parse = match hooks
        .reparse(&mut tx, unit, candidate.id, body.document_id, now)
        .await?
    {
        Reparse::Created(parse) | Reparse::Waiting(parse) => parse,
        Reparse::Pending => {
            return Err(ApiError::Conflict {
                detail: "A parse of this document is pending.",
            });
        }
        Reparse::NotEligible => return Err(not_eligible()),
    };
    repo::audit_logs::append(
        &mut tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor: scope.ctx.actor(),
            subject: Subject::Candidate(candidate.id),
            event: AuditEvent::ResumeParseRequested {
                document_id: body.document_id,
                parse_id: parse,
            },
            trace_id: TraceId::parse(trace_id(&request_id)),
            occurred_at: now,
        },
    )
    .await?;
    let parse = staff::parses(&mut tx, unit, candidate.id, Some(parse), now)
        .await?
        .pop()
        .ok_or_else(|| ApiError::internal("the new parse is missing"))?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok((StatusCode::ACCEPTED, no_store(summary(&parse)?)))
}

/// The `resume` member of each of `candidates` that has a document.
pub(crate) async fn candidate_summaries(
    tx: &mut TenantTx,
    state: &AppState,
    unit: BusinessUnitId,
    candidates: &[Candidate],
) -> Result<HashMap<CandidateId, CandidateResumeSummary>, ApiError> {
    let ids: Vec<CandidateId> = candidates.iter().map(|candidate| candidate.id).collect();
    staff::summaries(tx, &state.digest_keys, unit, &ids, state.clock.now())
        .await?
        .into_iter()
        .map(|(candidate, summary)| {
            Ok((
                candidate,
                CandidateResumeSummary {
                    latest_parse_id: summary.latest_parse_id,
                    status: summary
                        .status
                        .map(|status| decode(json!(status.as_str())))
                        .transpose()?,
                    authenticity_warning: summary.authenticity_warning,
                    pending_review_count: summary.pending_review_count,
                },
            ))
        })
        .collect()
}
