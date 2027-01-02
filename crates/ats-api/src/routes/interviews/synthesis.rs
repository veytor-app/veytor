//! A pending draft belongs to one transcript revision. Staff reads use the same
//! panel decision as interview access, under one tenant snapshot.
use super::*;
use ats_core::interviews::synthesis::{self, InterviewSynthesis, SynthesisRef, SynthesisStatus};
use serde::Serialize;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct LockedSynthesis {
    #[schema(example = true)]
    locked: bool,
}

#[derive(Serialize, ToSchema)]
#[serde(untagged)]
pub enum SynthesisResponse {
    Draft(InterviewSynthesis),
    Locked(LockedSynthesis),
}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/synthesis", tag = "recorded-interviews",
    operation_id = "requestInterviewSynthesis",
    params(("business_unit_id" = String, Path, format = "uuid"), ("interview_id" = String, Path, format = "uuid")),
    responses(
        (status = 202, description = "The pending draft, reused if one exists.", body = SynthesisRef),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "No transcript, no candidate segment, no template or consent required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate Anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Unavailable, or a lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn request_interview_synthesis(
    State(state): State<AppState>,
    StaffBusinessUnitScope(scope): StaffBusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<(StatusCode, Json<SynthesisRef>), ApiError> {
    let access = access(&scope)?;
    let id = InterviewId::from_uuid(path_id(&raw)?);
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let result = synthesis::request(&mut tx, access, id, &|| state.clock.now())
        .await
        .map_err(|error| interview_error(error, &state));
    let id = end_guarded(tx, result, state.lock_timeout).await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(SynthesisRef {
            id,
            status: SynthesisStatus::Pending,
        }),
    ))
}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/synthesis", tag = "recorded-interviews",
    operation_id = "getInterviewSynthesis",
    params(("business_unit_id" = String, Path, format = "uuid"), ("interview_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The current draft or the blind review lock.", body = SynthesisResponse),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "No visible draft.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_interview_synthesis(
    State(state): State<AppState>,
    StaffBusinessUnitScope(scope): StaffBusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<Json<SynthesisResponse>, ApiError> {
    let access = access(&scope)?;
    let id = InterviewId::from_uuid(path_id(&raw)?);
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let draft = synthesis::read(&mut tx, access, id)
        .await
        .map_err(|error| interview_error(error, &state))?;
    tx.commit().await?;
    Ok(Json(match draft {
        Some(draft) => SynthesisResponse::Draft(draft),
        None => SynthesisResponse::Locked(LockedSynthesis { locked: true }),
    }))
}
