//! Mailed-in resumes and their review (resume matching spec §§7.1, 7.4, 7.12; ADR 0016 A7).
//! Nothing here logs an address, a name, a subject, or a byte of a message.

use std::sync::Arc;

use ats_core::auth::permissions::UnitPermission;
use ats_core::fast_apply::upload::UPLOAD_WAIT;
use ats_core::fast_apply::upload::{self, Staged, Upload, UploadError};
use ats_core::ids::{BusinessUnitId, CandidateId, JobId};
use ats_core::privacy::audit::{AuditEvent, NewAuditEntry, Subject, TraceId};
use ats_core::repo;
use ats_core::repo::candidates::CreatedBy;
use ats_core::resumes::hooks::Hooks;
use ats_core::resumes::inbound::message::{self, Inbound, MessageError, VerifiedSender};
use ats_core::resumes::inbound::review::{self, Decision, ReviewError, Reviewer};
use ats_core::resumes::inbound::{self, Delivery, IntakeError, Outcome, Received};
use ats_core::resumes::staff;
use ats_core::tenancy::TenantTx;
use axum::Extension;
use axum::body::Bytes;
use axum::extract::{FromRequest, FromRequestParts, Path, RawPathParams, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{AuthContext, BusinessUnitScope};
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::fast_apply_contract::CandidateDocumentItem;
use crate::request_id::RequestId;
use crate::resume_matching_contract::{
    DocumentReviewDecision, InboundEmailResult, ResumeDocumentReviewStatus, ReviewResumeDocument,
};
use crate::routes::auth::trace_id;
use crate::routes::files::StorageNotConfigured;
use crate::routes::privacy_requests::no_store;
use crate::routes::staff_intake::{document_item, masker, reads_jobs, sees_documents};

/// The largest message the route reads (ADR 0016 A7).
pub(crate) const MAX_MESSAGE_BYTES: usize = 25 * 1024 * 1024;

fn path_id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|_| ApiError::NotFound)
}

fn invalid(code: &'static str, message: &'static str) -> ApiError {
    ApiError::Validation(vec![FieldError::with_code("", code, message)])
}

/// Who may post a message to a unit: its relay key, or a caller with `candidates.manage`.
pub struct Poster {
    ctx: AuthContext,
    unit: BusinessUnitId,
    relay: bool,
}

impl FromRequestParts<AppState> for Poster {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &AppState,
    ) -> Result<Self, ApiError> {
        let ctx = AuthContext::authenticate(parts, state).await?;
        let params = RawPathParams::from_request_parts(parts, state)
            .await
            .map_err(|_| ApiError::NotFound)?;
        let unit = params
            .iter()
            .find(|(name, _)| *name == crate::auth::scope::PATH_PARAMETER)
            .and_then(|(_, value)| Uuid::parse_str(value).ok())
            .map(BusinessUnitId::from_uuid)
            .ok_or(ApiError::NotFound)?;
        if let Some(own) = ctx.relay_key_unit() {
            // Another unit is not there for this key.
            if own != unit {
                return Err(ApiError::NotFound);
            }
            let mut tx = ctx.tenant_tx().await?;
            let found = repo::business_units::get(&mut tx, unit).await?;
            tx.commit().await?;
            if found.is_none_or(|unit| unit.is_archived()) {
                return Err(ApiError::NotFound);
            }
            return Ok(Self {
                ctx,
                unit,
                relay: true,
            });
        }
        let scope = BusinessUnitScope::for_unit(ctx, unit).await?;
        scope
            .ctx
            .require_in(unit, UnitPermission::CandidatesManage)?;
        Ok(Self {
            ctx: scope.ctx,
            unit,
            relay: false,
        })
    }
}

impl Poster {
    fn created_by(&self) -> Result<CreatedBy, ApiError> {
        match (self.ctx.user_id(), self.ctx.api_key_id()) {
            (Some(user), _) => Ok(CreatedBy::User(user)),
            (None, Some(key)) => Ok(CreatedBy::ApiKey(key)),
            (None, None) => Err(ApiError::Forbidden),
        }
    }

    /// A guarded transaction that may write for this poster. For a relay key it takes the
    /// organization's row, then the key's, and reads the key and the unit again, so a
    /// revocation or an archival that won is seen before anything is read or written
    /// (ADR 0007 §1, ADR 0016 A7).
    async fn admit(&self, state: &AppState) -> Result<TenantTx, ApiError> {
        let mut tx = self.ctx.guarded_tx(state.lock_timeout).await?;
        if !self.relay {
            return Ok(tx);
        }
        let id = self.ctx.api_key_id().ok_or(ApiError::Unauthenticated)?;
        repo::organizations::lock(&mut tx).await?;
        let key = repo::api_keys::share(&mut tx, id).await?;
        let now = state.clock.now();
        let key = key
            .filter(|key| {
                key.revoked_at.is_none()
                    && key.expires_at.is_none_or(|at| now < at)
                    && key.inbound_email_relay
            })
            .ok_or(ApiError::Unauthenticated)?;
        let unit = repo::business_units::get(&mut tx, self.unit).await?;
        if key.grant.business_unit_id != Some(self.unit)
            || unit.is_none_or(|unit| unit.is_archived())
        {
            return Err(ApiError::NotFound);
        }
        Ok(tx)
    }
}

/// Records that a message was refused, with the reason code and nothing of the message.
async fn refused(
    state: &AppState,
    poster: &Poster,
    request_id: &Option<Extension<RequestId>>,
    reason: &'static str,
) -> Result<(), ApiError> {
    let mut tx = poster.ctx.guarded_tx(state.lock_timeout).await?;
    repo::audit_logs::append(
        &mut tx,
        &NewAuditEntry {
            business_unit_id: Some(poster.unit),
            actor: poster.ctx.actor(),
            subject: Subject::BusinessUnit(poster.unit),
            event: AuditEvent::InboundEmailRefused { reason },
            trace_id: TraceId::parse(trace_id(request_id)),
            occurred_at: state.clock.now(),
        },
    )
    .await?;
    tx.commit().await.map_err(ApiError::commit_failed)
}

/// The reason code of a refused message and its answer.
fn refusal(error: MessageError) -> (&'static str, ApiError) {
    let validation = |code, message| (code, invalid(code, message));
    match error {
        MessageError::From => validation(
            "inbound_email.from_invalid",
            "The message needs exactly one From address.",
        ),
        MessageError::MessageId => validation(
            "inbound_email.message_id_invalid",
            "The message needs exactly one Message-ID.",
        ),
        MessageError::Structure => validation(
            "inbound_email.structure_limit",
            "The message has too many parts, levels or header bytes.",
        ),
        MessageError::TooManyAttachments => validation(
            "inbound_email.too_many_attachments",
            "The message has more than five resume attachments.",
        ),
        MessageError::AttachmentTooLarge => (
            "inbound_email.attachment_too_large",
            ApiError::ResumeTooLarge,
        ),
        MessageError::NoAttachment => (
            "inbound_email.no_accepted_attachment",
            ApiError::UnsupportedFile,
        ),
    }
}

fn read_message(
    raw: &[u8],
    relay: bool,
    authserv_id: Option<&str>,
) -> Result<(Inbound, Option<VerifiedSender>), (&'static str, ApiError)> {
    // Only the relay key's report counts. It is judged first, so an unverified message says
    // nothing else about itself.
    let sender = if relay {
        let verified = authserv_id.and_then(|id| message::verify_sender(raw, id).ok());
        let Some(verified) = verified else {
            const CODE: &str = "inbound_email.sender_unverified";
            return Err((
                CODE,
                invalid(CODE, "The relay's report does not verify the sender."),
            ));
        };
        Some(verified)
    } else {
        None
    };
    Ok((message::read(raw).map_err(refusal)?, sender))
}

fn intake_error(state: &AppState, error: IntakeError) -> ApiError {
    match error {
        IntakeError::NotFound => ApiError::NotFound,
        IntakeError::JobState(status) => ApiError::JobStateConflict { status },
        IntakeError::PipelineNotReady => ApiError::PipelineNotReady,
        IntakeError::RateLimited { retry_after } => ApiError::RateLimited { retry_after },
        IntakeError::Collision => ApiError::Conflict {
            detail: "A different message was already received under this Message-ID.",
        },
        IntakeError::Retry => ApiError::service_unavailable("the candidate changed; retry"),
        IntakeError::Lost => ApiError::service_unavailable("the upload was swept"),
        IntakeError::Db(ats_core::db::DbError::LockTimeout) => {
            ApiError::lock_timeout(state.lock_timeout)
        }
        IntakeError::Db(error) => error.into(),
    }
}

fn result(status: StatusCode, job: Option<JobId>, received: Received) -> Response {
    (
        status,
        no_store(InboundEmailResult {
            candidate_id: received.candidate.as_uuid(),
            created: received.created,
            job_id: job.map(JobId::as_uuid),
            document_ids: received.documents,
            review_status: ResumeDocumentReviewStatus::PendingReview,
        }),
    )
        .into_response()
}

async fn stage_attachments(
    state: &AppState,
    poster: &Poster,
    message: Arc<Inbound>,
    permit: ats_core::fast_apply::upload::Permit,
) -> Result<Vec<Staged>, ApiError> {
    let store = state
        .storage
        .as_ref()
        .ok_or_else(|| ApiError::service_unavailable(StorageNotConfigured))?
        .store();
    let pool = state.pool.clone();
    let clock = Arc::clone(&state.clock);
    let organization = poster.ctx.organization_id;
    let unit = poster.unit;
    // The task owns the permit: a client that goes away does not free the place before the
    // writes end (ADR 0014 A5).
    tokio::spawn(async move {
        let _permit = permit;
        let mut staged = Vec::new();
        for attachment in &message.attachments {
            let upload = Upload {
                organization,
                business_unit_id: unit,
                bytes: &attachment.bytes,
                kind: attachment.kind,
            };
            staged.push(upload::stage(&pool, store.as_ref(), &upload, clock.as_ref()).await?);
        }
        Ok::<_, UploadError>(staged)
    })
    .await
    .map_err(|_| ApiError::service_unavailable("the upload did not finish"))?
    .map_err(|error| match error {
        UploadError::Db(error) => ApiError::from(error),
        UploadError::Storage(error) => ApiError::from(error),
    })
}

#[derive(Deserialize)]
pub struct Destination {
    job_id: Option<String>,
}

/// Receive a mailed-in message.
///
/// For the unit's inbound relay key, or a caller with `candidates.manage`. Every attached resume
/// waits for a person's review, and no application is created. The relay key's message must carry
/// its server's `Authentication-Results` as the first header field, with an aligned DMARC pass.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/inbound-email", tag = "candidates",
    operation_id = "receiveInboundEmail",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = Option<String>, Query, format = "uuid", description = "The job the address is for.")),
    request_body(content = String, content_type = "message/rfc822", description = "The message, at most 25 MiB."),
    responses(
        (status = 201, description = "Stored for review.", body = InboundEmailResult),
        (status = 200, description = "The earlier result of the same receipt key.", body = InboundEmailResult),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Job-state-conflict, pipeline-not-ready, or a different message under this Message-ID.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 413, description = "Payload too large.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Unsupported-file or validation-failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "When the client may retry."))),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn receive_inbound_email(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    poster: Poster,
    axum::extract::Query(destination): axum::extract::Query<Destination>,
    request: Request,
) -> Result<Response, ApiError> {
    let job = destination
        .job_id
        .as_deref()
        .map(|raw| path_id(raw).map(JobId::from_uuid))
        .transpose()?;
    // Before the body is read into memory.
    let Some(permit) = state
        .upload_admission
        .acquire_staff(poster.ctx.organization_id, UPLOAD_WAIT)
        .await
    else {
        return Err(ApiError::service_unavailable("the upload limit is full"));
    };
    let raw = Bytes::from_request(request, &state)
        .await
        .map_err(|error| {
            if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
                ApiError::PayloadTooLarge
            } else {
                ApiError::MalformedRequest
            }
        })?;
    let authserv_id = state.inbound_email.authserv_id.clone();
    let relay = poster.relay;
    let read =
        tokio::task::spawn_blocking(move || read_message(&raw, relay, authserv_id.as_deref()))
            .await
            .map_err(|_| ApiError::internal("reading the message failed"))?;
    let (message, sender) = match read {
        Ok((message, sender)) => (Arc::new(message), sender),
        Err((reason, error)) => {
            refused(&state, &poster, &request_id, reason).await?;
            return Err(error);
        }
    };

    let delivery = Delivery {
        unit: poster.unit,
        job,
        message: &message,
        sender: sender.as_ref(),
        posted_by: poster.created_by()?,
        trace_id: TraceId::parse(trace_id(&request_id)),
    };
    let queue = state.resume_queue().await?;
    let hooks = Hooks {
        keys: &state.digest_keys,
        queue,
    };
    let per_hour = state.inbound_email.new_candidates_per_hour;
    // Refused before any file is stored.
    let mut tx = poster.admit(&state).await?;
    let earlier = inbound::preflight(&mut tx, hooks, &delivery, per_hour, state.clock.now())
        .await
        .map_err(|error| intake_error(&state, error))?;
    drop(tx);
    if let Some(received) = earlier {
        return Ok(result(StatusCode::OK, job, received));
    }

    let staged = stage_attachments(&state, &poster, Arc::clone(&message), permit).await?;
    let intake = inbound::Intake {
        hooks,
        per_hour,
        phone_channel: ats_core::privacy::notice::PhoneChannel::None,
        public_origin: state.auth.public_origin.as_deref(),
    };
    let mut attempts = 0;
    let (mut tx, outcome) = loop {
        let mut tx = poster.admit(&state).await?;
        let now = state.clock.now();
        match inbound::receive(&mut tx, &intake, &delivery, &staged, now).await {
            // A concurrent write took the address: the second run finds its candidate.
            Err(IntakeError::Retry) if attempts == 0 => attempts += 1,
            outcome => break (tx, outcome.map_err(|error| intake_error(&state, error))?),
        }
    };
    match outcome {
        Outcome::Duplicate(received) => {
            drop(tx);
            Ok(result(StatusCode::OK, job, received))
        }
        Outcome::Stored { received, notice } => {
            crate::routes::candidates::enqueue_notice(
                &state,
                &mut tx,
                poster.unit,
                received.candidate,
                notice,
            )
            .await?;
            tx.commit().await.map_err(ApiError::commit_failed)?;
            crate::routes::candidates::send_notice(
                &state,
                poster.ctx.organization_id,
                poster.unit,
                received.candidate,
                notice,
                &request_id,
            );
            state.live.notify_poll();
            Ok(result(StatusCode::CREATED, job, received))
        }
    }
}

fn review_error(state: &AppState, error: ReviewError) -> ApiError {
    match error {
        ReviewError::NotFound => ApiError::NotFound,
        ReviewError::NotPending => ApiError::Conflict {
            detail: "The document does not wait for a review.",
        },
        ReviewError::Forbidden => ApiError::Forbidden,
        ReviewError::Application(error) => {
            crate::routes::pipeline::application_error(error, state.lock_timeout)
        }
        ReviewError::Db(ats_core::db::DbError::LockTimeout) => {
            ApiError::lock_timeout(state.lock_timeout)
        }
        ReviewError::Db(error) => error.into(),
    }
}

/// Accept or reject a resume that waits for review.
///
/// Requires `candidates.manage` and a signed-in user: an API key gets `403`. Accepting a mailed-in
/// document whose message named a job also creates the application, which requires
/// `applications.manage`, or links the one the candidate has.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents/{document_id}/review", tag = "candidates",
    operation_id = "reviewCandidateDocument",
    params(("business_unit_id" = String, Path, format = "uuid"), ("candidate_id" = String, Path, format = "uuid"), ("document_id" = String, Path, format = "uuid")),
    request_body = ReviewResumeDocument,
    responses(
        (status = 200, description = "Accepted.", body = CandidateDocumentItem),
        (status = 204, description = "Rejected."),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict, job-state-conflict, or pipeline-not-ready.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn review_candidate_document(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_candidate, raw_document)): Path<(String, String, String)>,
    ApiJson(body): ApiJson<ReviewResumeDocument>,
) -> Result<Response, ApiError> {
    let unit = scope.business_unit.id;
    let candidate = CandidateId::from_uuid(path_id(&raw_candidate)?);
    let document = path_id(&raw_document)?;
    let stages = state.stage_entry_queue().await?;
    let queue = state.resume_queue().await?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    repo::candidates::get(&mut tx, unit, candidate)
        .await?
        .ok_or(ApiError::NotFound)?;
    scope
        .ctx
        .require_in(unit, UnitPermission::CandidatesManage)?;
    // A person decides, never a key.
    let user = scope
        .ctx
        .session()
        .and(scope.ctx.user_id())
        .ok_or(ApiError::Forbidden)?;
    let held = repo::candidates::get_for_update(&mut tx, unit, candidate)
        .await?
        .ok_or(ApiError::NotFound)?;
    if held.is_anonymized() {
        return Err(ApiError::CandidateAnonymized);
    }
    let decision = match body.decision {
        DocumentReviewDecision::Accept => Decision::Accept,
        DocumentReviewDecision::Reject => Decision::Reject,
    };
    let reviewer = Reviewer {
        by: CreatedBy::User(user),
        creates_applications: scope
            .ctx
            .require_in(unit, UnitPermission::ApplicationsManage)
            .is_ok(),
        trace_id: TraceId::parse(trace_id(&request_id)),
    };
    review::review(
        &mut tx,
        Hooks {
            keys: &state.digest_keys,
            queue,
        },
        stages,
        unit,
        candidate,
        document,
        decision,
        &reviewer,
        state.clock.now(),
    )
    .await
    .map_err(|error| review_error(&state, error))?;
    let response = match decision {
        Decision::Reject => StatusCode::NO_CONTENT.into_response(),
        Decision::Accept => {
            let stored = staff::documents(&mut tx, unit, candidate)
                .await?
                .into_iter()
                .find(|stored| stored.id.as_uuid() == document)
                .ok_or_else(|| ApiError::internal("the accepted document is missing"))?;
            let named = sees_documents(&masker(&state, &scope));
            no_store(document_item(stored, named, reads_jobs(&scope))?).into_response()
        }
    };
    tx.commit().await.map_err(ApiError::commit_failed)?;
    state.live.notify_poll();
    Ok(response)
}
