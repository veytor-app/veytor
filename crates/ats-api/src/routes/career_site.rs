//! The career site operations (career site spec §7.2 to §7.5). The staff routes belong to one
//! business unit and need `career_site.manage`, which no API key holds; the public routes take
//! no credential and answer every miss with the one public `404`.

use ats_core::ai::{AiCallContext, LlmError, UsageOutcome};
use ats_core::auth::permissions::UnitPermission;
use ats_core::career_site::document::CareerSiteThemeMode;
use ats_core::career_site::generate::{self, Brief, Mode};
use ats_core::career_site::inspirations;
use ats_core::career_site::public;
use ats_core::career_site::publish::{Publish, PublishOutcome, publish};
use ats_core::career_site::revisions::{
    self, InsertError, NewDraft, PromptKind, Revision, RevisionStatus, SlugError,
};
use ats_core::career_site::theme::{CareerSitePalette, resolve, surfaces};
use ats_core::ids::{BusinessUnitId, CareerSiteRevisionId, JobId, UserId};
use ats_core::jobs::JobLanguage;
use ats_core::jobs::drafts::{self, ListCursor};
use ats_core::privacy::audit::{AuditEvent, NewAuditEntry, Subject, TraceId};
use ats_core::repo::{audit_logs, business_units, career_site_brief, organizations};
use ats_core::tenancy::TenantTx;
use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::{Extension, Json};
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{AuthContext, BusinessUnitScope, Principal};
use crate::career_site_contract::*;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::public_jobs::{PublicRouteError, no_store};
use crate::routes::team::database_error;

const DEFAULT_LIMIT: u32 = 50;
const MAX_LIMIT: u32 = 100;

fn require_manage(scope: &BusinessUnitScope) -> Result<BusinessUnitId, ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::CareerSiteManage)?;
    Ok(unit)
}

/// The permission is one no API key holds, so the caller is a user.
fn user_id(scope: &BusinessUnitScope) -> Result<UserId, ApiError> {
    match scope.ctx.principal {
        Principal::User { user_id, .. } => Ok(user_id),
        Principal::ApiKey { .. } => Err(ApiError::Forbidden),
    }
}

fn revision_id(raw: &str) -> Result<CareerSiteRevisionId, ApiError> {
    Uuid::parse_str(raw)
        .map(CareerSiteRevisionId::from_uuid)
        .map_err(|_| ApiError::NotFound)
}

fn invalid(pointer: impl Into<String>, message: &str, code: &str) -> ApiError {
    let mut error = FieldError::new(pointer, message);
    error.code = Some(code.to_owned());
    ApiError::Validation(vec![error])
}

fn insert_error(error: InsertError) -> ApiError {
    match error {
        InsertError::Invalid(violations) => ApiError::Validation(
            violations
                .into_iter()
                .map(|violation| {
                    let mut error = FieldError::new(
                        format!("/document{}", violation.pointer),
                        "This value is not allowed in a career site.",
                    );
                    error.code = Some(violation.code.to_owned());
                    error
                })
                .collect(),
        ),
        InsertError::ParentNotFound => ApiError::NotFound,
        InsertError::Db(error) => error.into(),
    }
}

fn palette(brand: &str, mode: CareerSiteThemeMode) -> Result<CareerSitePalette, ApiError> {
    resolve(brand, mode).ok_or_else(|| ApiError::internal("a stored brand color is not a color"))
}

fn metadata(revision: &Revision) -> Result<CareerSiteRevisionMetadata, ApiError> {
    let theme = &revision.document.theme;
    Ok(CareerSiteRevisionMetadata {
        id: revision.id,
        status: match revision.status {
            RevisionStatus::Draft => CareerSiteRevisionStatus::Draft,
            RevisionStatus::Published => CareerSiteRevisionStatus::Published,
            RevisionStatus::Archived => CareerSiteRevisionStatus::Archived,
        },
        parent_revision_id: revision.parent_revision_id,
        language: revision.language.into(),
        palette: palette(&theme.brand_primary_color, theme.theme_mode)?,
        created_by: revision.created_by.as_uuid(),
        created_at: revision.created_at.to_string(),
        published_at: revision.published_at.map(|at| at.to_string()),
    })
}

fn revision_body(revision: Revision) -> Result<CareerSiteRevision, ApiError> {
    Ok(CareerSiteRevision {
        metadata: metadata(&revision)?,
        prompt_history: revision
            .prompt_history
            .into_iter()
            .map(|entry| CareerSitePromptEntry {
                kind: match entry.kind {
                    PromptKind::Generate => CareerSitePromptKind::Generate,
                    PromptKind::Refine => CareerSitePromptKind::Refine,
                },
                prompt: entry.prompt,
                author_user_id: entry.author_user_id,
                at: entry.at,
            })
            .collect(),
        document: revision.document,
    })
}

async fn settings_body(
    state: &AppState,
    tx: &mut TenantTx,
    unit: BusinessUnitId,
) -> Result<CareerSiteSettings, ApiError> {
    let settings = revisions::settings(tx, unit).await?;
    let public_url = match (&state.auth.public_origin, &settings.career_site_slug) {
        (Some(origin), Some(slug)) => {
            let organization = organizations::current(tx)
                .await?
                .ok_or(ApiError::NotFound)?;
            Some(format!("{origin}/careers/{}/{slug}", organization.slug))
        }
        _ => None,
    };
    Ok(CareerSiteSettings {
        career_site_slug: settings.career_site_slug,
        public_url,
        published_revision_id: settings.published_revision_id,
        latest_revision_id: settings.latest_revision_id,
        surfaces: surfaces(),
    })
}

/// The unit's career site settings.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/career-site", tag = "career-site",
    operation_id = "getCareerSiteSettings",
    description = "Requires a user session with career_site.manage.",
    params(("business_unit_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Success.", body = CareerSiteSettings),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_career_site_settings(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
) -> Result<Json<CareerSiteSettings>, ApiError> {
    let unit = require_manage(&scope)?;
    let mut tx = scope.ctx.tenant_tx().await?;
    let body = settings_body(&state, &mut tx, unit).await?;
    tx.commit().await?;
    Ok(Json(body))
}

/// Sets the public address of the unit's career site.
#[utoipa::path(
    patch, path = "/v1/business-units/{business_unit_id}/career-site", tag = "career-site",
    operation_id = "updateCareerSiteSettings",
    description = "Requires a user session with career_site.manage.",
    params(("business_unit_id" = String, Path, format = "uuid")),
    request_body = UpdateCareerSiteSettings,
    responses(
        (status = 200, description = "Success.", body = CareerSiteSettings),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Career-site-conflict or slug already in use.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn update_career_site_settings(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    ApiJson(request): ApiJson<UpdateCareerSiteSettings>,
) -> Result<Json<CareerSiteSettings>, ApiError> {
    let unit = require_manage(&scope)?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    revisions::set_slug(&mut tx, unit, &request.career_site_slug)
        .await
        .map_err(|error| match error {
            SlugError::Invalid => invalid(
                "/career_site_slug",
                "Use 3 to 63 lowercase letters, digits, and inner hyphens; not `jobs`.",
                "career_site.slug",
            ),
            SlugError::UnitNotFound => ApiError::NotFound,
            SlugError::Fixed => ApiError::CareerSiteConflict {
                detail: "The slug cannot change after the first publish.",
                current: None,
            },
            SlugError::Taken => ApiError::Conflict {
                detail: "Another business unit has this career site slug.",
            },
            SlugError::Db(error) => database_error(error, state.lock_timeout),
        })?;
    let body = settings_body(&state, &mut tx, unit).await?;
    tx.commit().await?;
    Ok(Json(body))
}

/// The inspiration catalogue of one vertical.
#[utoipa::path(
    get, path = "/v1/career-site/inspirations", tag = "career-site",
    operation_id = "listCareerSiteInspirations",
    description = "Requires a user session with career_site.manage in at least one business unit.",
    params(ListCareerSiteInspirations),
    responses(
        (status = 200, description = "Success.", body = CareerSiteInspirationList),
        (status = 400, description = "Missing or unknown vertical or language.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_career_site_inspirations(
    ctx: AuthContext,
    query: Result<Query<ListCareerSiteInspirations>, QueryRejection>,
) -> Result<Json<CareerSiteInspirationList>, ApiError> {
    require_manage_somewhere(&ctx).await?;
    let Query(query) = query.map_err(|_| ApiError::MalformedRequest)?;
    let language = query.language.map_or(JobLanguage::EnUs, JobLanguage::from);
    let items = inspirations::for_vertical(query.vertical, language)
        .into_iter()
        .map(|preset| {
            let palette = preset
                .palette()
                .ok_or_else(|| ApiError::internal("a preset color is not a color"))?;
            Ok(CareerSiteInspirationItem { preset, palette })
        })
        .collect::<Result<_, ApiError>>()?;
    Ok(Json(CareerSiteInspirationList { items }))
}

/// `career_site.manage` in at least one active unit: the catalogue belongs to no unit.
async fn require_manage_somewhere(ctx: &AuthContext) -> Result<(), ApiError> {
    let mut tx = ctx.tenant_tx().await?;
    let units = business_units::list(&mut tx, &ctx.visible_business_units(), false).await?;
    tx.commit().await?;
    let holds = units.iter().any(|unit| {
        ctx.require_in(unit.id, UnitPermission::CareerSiteManage)
            .is_ok()
    });
    if holds {
        Ok(())
    } else {
        Err(ApiError::Forbidden)
    }
}

/// The unit's revisions, newest first, without their documents.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/career-site/revisions", tag = "career-site",
    operation_id = "listCareerSiteRevisions",
    description = "Requires a user session with career_site.manage.",
    params(("business_unit_id" = String, Path, format = "uuid"), ListCareerSiteRevisions),
    responses(
        (status = 200, description = "Success.", body = CareerSiteRevisionPage),
        (status = 400, description = "Malformed cursor.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_career_site_revisions(
    scope: BusinessUnitScope,
    query: Result<Query<ListCareerSiteRevisions>, QueryRejection>,
) -> Result<Json<CareerSiteRevisionPage>, ApiError> {
    let unit = require_manage(&scope)?;
    let Query(query) = query.map_err(|_| ApiError::MalformedRequest)?;
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(invalid("/limit", "Use 1 to 100.", "career_site.limit"));
    }
    let after = query
        .cursor
        .as_deref()
        .map(|text| ListCursor::decode(text).ok_or(ApiError::MalformedRequest))
        .transpose()?
        .map(|cursor| {
            let id = CareerSiteRevisionId::from_uuid(cursor.id.as_uuid());
            (cursor.created_at, id)
        });
    let mut tx = scope.ctx.tenant_tx().await?;
    let page = revisions::list(&mut tx, unit, after, limit).await?;
    tx.commit().await?;
    Ok(Json(CareerSiteRevisionPage {
        items: page
            .items
            .into_iter()
            .map(|item| {
                Ok(CareerSiteRevisionListItem {
                    metadata: metadata(&item.revision)?,
                    prompt: item.prompt,
                })
            })
            .collect::<Result<_, ApiError>>()?,
        next_cursor: page.next.map(|(created_at, id)| {
            ListCursor {
                created_at,
                id: JobId::from_uuid(id.as_uuid()),
            }
            .encode()
        }),
    }))
}

/// Stores a document edited by hand as a new draft.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/career-site/revisions", tag = "career-site",
    operation_id = "saveCareerSiteRevision",
    description = "Requires a user session with career_site.manage.",
    params(("business_unit_id" = String, Path, format = "uuid")),
    request_body = SaveCareerSiteRevision,
    responses(
        (status = 201, description = "Created.", body = CareerSiteRevision),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn save_career_site_revision(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    ApiJson(request): ApiJson<SaveCareerSiteRevision>,
) -> Result<(StatusCode, Json<CareerSiteRevision>), ApiError> {
    let unit = require_manage(&scope)?;
    let author = user_id(&scope)?;
    let mut tx = scope.ctx.tenant_tx().await?;
    let revision = revisions::insert(
        &mut tx,
        NewDraft {
            unit,
            parent_revision_id: request.parent_revision_id,
            language: request.language.into(),
            document: request.document,
            prompt: None,
            author,
            actor: scope.ctx.actor(),
            trace_id: TraceId::parse(trace_id(&request_id)),
            at: state.clock.now(),
        },
    )
    .await
    .map_err(insert_error)?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(revision_body(revision)?)))
}

/// One revision with its document and prompt history.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/career-site/revisions/{revision_id}", tag = "career-site",
    operation_id = "getCareerSiteRevision",
    description = "Requires a user session with career_site.manage.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("revision_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Success.", body = CareerSiteRevision),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_career_site_revision(
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
) -> Result<Json<CareerSiteRevision>, ApiError> {
    let unit = require_manage(&scope)?;
    let id = revision_id(&raw_id)?;
    let mut tx = scope.ctx.tenant_tx().await?;
    let revision = revisions::get(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    tx.commit().await?;
    Ok(Json(revision_body(revision)?))
}

/// Writes a new draft from a prompt: a whole site, or a change of the parent revision.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/career-site/revisions/generate", tag = "career-site",
    operation_id = "generateCareerSiteRevision",
    description = "Requires a user session with career_site.manage.",
    params(("business_unit_id" = String, Path, format = "uuid")),
    request_body = GenerateCareerSiteRevision,
    responses(
        (status = 201, description = "Created.", body = CareerSiteRevision),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "AI not configured.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 413, description = "The rendered prompt exceeds the input limit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "The gateway rate limit or token budget is exhausted.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "When the client may retry."))),
        (status = 502, description = "Provider or structured output failure.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn generate_career_site_revision(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    ApiJson(request): ApiJson<GenerateCareerSiteRevision>,
) -> Result<(StatusCode, Json<CareerSiteRevision>), ApiError> {
    let unit = require_manage(&scope)?;
    let author = user_id(&scope)?;
    if !(1..=generate::MAX_PROMPT_CHARS).contains(&request.prompt.chars().count())
        || request.prompt.trim().is_empty()
    {
        return Err(invalid(
            "/prompt",
            "Write 1 to 2,000 characters.",
            "career_site.length",
        ));
    }
    // Refused before the call: PostgreSQL stores no NUL in the prompt history.
    if drafts::has_control_characters(&request.prompt, true) {
        return Err(invalid(
            "/prompt",
            "Remove control characters.",
            "career_site.control_character",
        ));
    }
    let preset = match &request.inspiration_preset_id {
        Some(id) => Some(
            inspirations::find(id, request.language.into()).ok_or_else(|| {
                invalid(
                    "/inspiration_preset_id",
                    "Choose a preset of the catalogue.",
                    "career_site.unknown_preset",
                )
            })?,
        ),
        None => None,
    };
    // First transaction: read and commit. None stays open across the AI call (ADR 0005 §3).
    let mut tx = scope.ctx.tenant_tx().await?;
    let parent = match request.parent_revision_id {
        Some(id) => Some(
            revisions::get(&mut tx, unit, id)
                .await?
                .ok_or(ApiError::NotFound)?
                .document,
        ),
        None => None,
    };
    let unit_display_name = match scope.business_unit.branding_config.display_name.clone() {
        Some(name) if !name.is_empty() => name,
        _ => {
            organizations::current(&mut tx)
                .await?
                .ok_or(ApiError::NotFound)?
                .name
        }
    };
    let open_jobs = career_site_brief::open_jobs(&mut tx, unit).await?;
    tx.commit().await?;
    let gateway = state.llm_gateway.clone().ok_or(ApiError::AiNotConfigured)?;
    let ctx = AiCallContext {
        organization_id: scope.ctx.organization_id.as_uuid(),
        purpose: generate::PURPOSE,
        request_id: trace_id(&request_id).to_owned(),
    };
    // A refusal here writes nothing.
    gateway.admit_authoring(ctx.organization_id, scope.ctx.actor())?;
    // Detached, so a dropped request still records what the gateway did.
    tokio::spawn(async move {
        let language = request.language.into();
        let brief = Brief {
            prompt: &request.prompt,
            language,
            unit_display_name: &unit_display_name,
            industry_vertical: scope.business_unit.industry_vertical,
            company_summary: scope.business_unit.company_summary.as_deref(),
            accent_color: scope.business_unit.branding_config.accent_color.as_deref(),
            open_jobs: &open_jobs,
            preset: preset.as_ref(),
            parent: parent.as_ref(),
        };
        let kind = match brief.mode() {
            Mode::Generate => PromptKind::Generate,
            Mode::Refine => PromptKind::Refine,
        };
        let (result, tracked) = generate::draft(&gateway, &ctx, &brief).await;
        let at = state.clock.now();
        let actor = scope.ctx.actor();
        let trace = TraceId::parse(&ctx.request_id);
        let mut tx = scope.ctx.tenant_tx().await?;
        if let Some(tracked) = tracked {
            let outcome = result
                .as_ref()
                .err()
                .map_or(UsageOutcome::Success, LlmError::outcome);
            audit_logs::append(
                &mut tx,
                &NewAuditEntry {
                    business_unit_id: Some(unit),
                    actor,
                    subject: Subject::BusinessUnit(unit),
                    event: AuditEvent::CareerSiteAiGenerated {
                        provider: tracked.provider.map(|p| p.as_str()),
                        model: tracked.model,
                        usage_record_id: tracked.usage_record_id,
                        outcome: outcome.as_str(),
                    },
                    trace_id: trace.clone(),
                    occurred_at: at,
                },
            )
            .await?;
        }
        let document = match result {
            Ok(document) => document,
            Err(error) => {
                tx.commit().await?;
                return Err(match error {
                    LlmError::NotConfigured => ApiError::AiNotConfigured,
                    error => error.into(),
                });
            }
        };
        let revision = revisions::insert(
            &mut tx,
            NewDraft {
                unit,
                parent_revision_id: request.parent_revision_id,
                language,
                document,
                prompt: Some((kind, request.prompt)),
                author,
                actor,
                trace_id: trace,
                at,
            },
        )
        .await
        .map_err(insert_error)?;
        tx.commit().await?;
        Ok((StatusCode::CREATED, Json(revision_body(revision)?)))
    })
    .await
    .map_err(ApiError::service_unavailable)?
}

/// Makes a revision the live one. Publishing an earlier revision is a rollback.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/career-site/revisions/{revision_id}/publish", tag = "career-site",
    operation_id = "publishCareerSiteRevision",
    description = "Requires a user session with career_site.manage.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("revision_id" = String, Path, format = "uuid")),
    request_body = PublishCareerSiteRevision,
    responses(
        (status = 200, description = "Success.", body = CareerSiteRevision),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Career-site-conflict, with the current revision if the expectation was stale.", body = CareerSitePublishConflict, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn publish_career_site_revision(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
    ApiJson(request): ApiJson<PublishCareerSiteRevision>,
) -> Result<Json<CareerSiteRevision>, ApiError> {
    let unit = require_manage(&scope)?;
    let target = revision_id(&raw_id)?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let outcome = publish(
        &mut tx,
        Publish {
            unit,
            target,
            expected: request.expected_published_revision_id,
            actor: scope.ctx.actor(),
            trace_id: TraceId::parse(trace_id(&request_id)),
            at: state.clock.now(),
        },
    )
    .await
    .map_err(|error| database_error(error, state.lock_timeout))?;
    let revision = match outcome {
        PublishOutcome::Published(stored) => Revision::try_from(*stored)?,
        PublishOutcome::NotFound => return Err(ApiError::NotFound),
        PublishOutcome::SlugMissing => {
            return Err(ApiError::CareerSiteConflict {
                detail: "Set the career site slug before the first publish.",
                current: None,
            });
        }
        PublishOutcome::Conflict { current } => {
            return Err(ApiError::CareerSiteConflict {
                detail: "Another revision was published first.",
                current: Some(current),
            });
        }
    };
    tx.commit().await?;
    Ok(Json(revision_body(revision)?))
}

/// An organization's published career sites.
///
/// Public: no credential. An unknown organization and one without a published site get the same
/// `404`.
#[utoipa::path(
    get, path = "/v1/public/organizations/{organization_slug}/career-sites", tag = "career-site",
    operation_id = "listPublicCareerSites",
    params(("organization_slug" = String, Path)),
    responses(
        (status = 200, description = "Success.", body = PublicCareerSites),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_public_career_sites(
    State(state): State<AppState>,
    slug: Result<Path<String>, PathRejection>,
) -> Result<Response, PublicRouteError> {
    let Path(slug) = slug.map_err(|_| PublicRouteError::NotFound)?;
    let items = public::list_sites(&state.pool, &slug)
        .await?
        .into_iter()
        .map(|site| PublicCareerSiteListing {
            career_site_slug: site.career_site_slug,
            display_name: site.display_name,
        })
        .collect();
    Ok(no_store(Json(PublicCareerSites { items })))
}

/// A published career site. Drafts and prompt history are never served.
///
/// Public: no credential. Every way of finding nothing is the same `404`.
#[utoipa::path(
    get, path = "/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}", tag = "career-site",
    operation_id = "getPublicCareerSite",
    params(("organization_slug" = String, Path), ("career_site_slug" = String, Path)),
    responses(
        (status = 200, description = "Success.", body = PublicCareerSite),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_public_career_site(
    State(state): State<AppState>,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<Response, PublicRouteError> {
    let Path((slug, site_slug)) = path.map_err(|_| PublicRouteError::NotFound)?;
    let site = public::get_site(&state.pool, &slug, &site_slug).await?;
    let theme = site.document.theme;
    let palette =
        palette(&theme.brand_primary_color, theme.theme_mode).map_err(PublicRouteError::Other)?;
    Ok(no_store(Json(PublicCareerSite {
        career_site_slug: site.career_site_slug,
        display_name: site.display_name,
        language: site.language.into(),
        theme: PublicCareerSiteTheme {
            theme_mode: theme.theme_mode,
            font_pair: theme.font_pair,
            archetype: theme.archetype,
            surface_style: theme.surface_style,
            corner_radius: theme.corner_radius,
            density: theme.density,
            hero_variant: theme.hero_variant,
            logo_url: theme.logo_url,
            palette,
            surfaces: surfaces(),
        },
        blocks: site.document.blocks,
        published_at: site.published_at.to_string(),
    })))
}
