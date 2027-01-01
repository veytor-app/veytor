//! Fast Apply (career-site-and-fast-apply §7.6). Public routes: no credential, in the
//! `AuthContext` allowlist, and every way of finding nothing is the public job pages' `404`.

use std::sync::Arc;

use ats_core::auth::validate::normalize_slug;
use ats_core::country_packs::TaxIdKind;
use ats_core::country_packs::privacy::{NoticeLocale, Purpose};
use ats_core::fast_apply::apply::{self, ApplyError, IpLimit, Ticked};
use ats_core::fast_apply::{codes, form, talent_pool};
use ats_core::identity::challenge::organization_by_slug;
use ats_core::ids::JobId;
use ats_core::jobs::DisqualifyingAnswer;
use axum::Extension;
use axum::Json;
use axum::extract::multipart::{MultipartError, MultipartRejection};
use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{FromRequest, Multipart, Request};
use axum::extract::{Path, Query, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::ClientIp;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::fast_apply_contract::{
    ApplicationCodeChallenge, ApplicationCodeRequest, ApplicationConsentChoice,
    ApplicationConsentPurpose, ApplicationController, ApplicationFileType, ApplicationFiles,
    ApplicationForm, ApplicationFormJob, ApplicationFormQuestion, ApplicationInput,
    ApplicationPrivacy, ApplicationPrivacyNotice, ApplicationPurpose, ApplicationPurposeNotice,
    ApplicationReceipt, ApplicationTaxIdField, ApplicationTaxIdKind, ApplicationUpload,
    KnockoutAnswerValue, TalentPoolForm, TalentPoolInput, TalentPoolUpload,
};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::jobs::JobLanguageName;
use crate::routes::portal::{NoAuthorization, public_origin};
use crate::routes::portal_codes::spawn_delivery;
use crate::routes::public_jobs::PublicRouteError;

/// The largest application request: a 10 MiB resume and the `application` part.
pub(crate) const MAX_APPLICATION_BODY_BYTES: usize = 11 * 1024 * 1024;

#[derive(Deserialize)]
pub struct FormQuery {
    locale: Option<String>,
}

/// The application form of an open job.
///
/// Public: no credential. A job in any status but `open`, another organization's job, an unknown
/// job, and an unknown organization all get the same `404`.
#[utoipa::path(
    get,
    path = "/v1/public/organizations/{organization_slug}/jobs/{job_id}/application-form",
    tag = "fast-apply",
    operation_id = "getApplicationForm",
    params(
        ("organization_slug" = String, Path, description = "The organization's slug."),
        ("job_id" = String, Path, format = "uuid", description = "The job's ID."),
        ("locale" = Option<JobLanguageName>, Query, description = "The notices' language. en-US when absent."),
    ),
    responses(
        (status = 200, description = "The form.", body = ApplicationForm),
        (status = 404, description = "Not Found: the same answer whatever the cause.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_application_form(
    State(state): State<AppState>,
    path: Result<Path<(String, String)>, PathRejection>,
    query: Result<Query<FormQuery>, QueryRejection>,
) -> Result<Response, PublicRouteError> {
    let Path((slug, raw_id)) = path.map_err(|_| PublicRouteError::NotFound)?;
    let id = Uuid::parse_str(&raw_id)
        .map(JobId::from_uuid)
        .map_err(|_| PublicRouteError::NotFound)?;
    let origin = state.auth.public_origin.as_deref().unwrap_or_default();
    let found = form::get(
        &state.pool,
        &state.digest_keys,
        origin,
        &slug,
        id,
        notice_locale(query),
    )
    .await?;
    let mut response = (StatusCode::OK, Json(body(found))).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

fn body(found: form::ApplicationForm) -> ApplicationForm {
    ApplicationForm {
        job: ApplicationFormJob {
            id: found.job_id.as_uuid(),
            title: found.title,
            language: found.language.into(),
        },
        form_revision: found.form_revision,
        knockout_questions: found
            .knockout_questions
            .into_iter()
            .map(|question| ApplicationFormQuestion {
                id: question.id,
                question: question.question,
            })
            .collect(),
        tax_id: found.tax_id.and_then(tax_id_field),
        privacy: privacy(Shown {
            controller_display_name: found.controller_display_name,
            privacy_contact_email: found.privacy_contact_email,
            pack: found.privacy_pack,
            privacy_notice: found.privacy_notice,
            purposes: found.purposes,
        }),
        files: files(),
    }
}

/// What a public form says about its controller and notices.
struct Shown {
    controller_display_name: String,
    privacy_contact_email: Option<String>,
    pack: &'static str,
    privacy_notice: form::FormNotice,
    purposes: Vec<(Purpose, form::FormNotice)>,
}

fn privacy(shown: Shown) -> ApplicationPrivacy {
    ApplicationPrivacy {
        controller: ApplicationController {
            display_name: shown.controller_display_name,
            privacy_contact_email: shown.privacy_contact_email,
        },
        privacy_notice: ApplicationPrivacyNotice {
            pack: shown.pack.to_owned(),
            version: shown.privacy_notice.version,
            sha256: shown.privacy_notice.sha256,
            text: shown.privacy_notice.text,
        },
        purposes: shown
            .purposes
            .into_iter()
            .filter_map(|(purpose, notice)| {
                let purpose = match purpose {
                    Purpose::AiScoring => ApplicationConsentPurpose::AiScoring,
                    Purpose::TalentPool => ApplicationConsentPurpose::TalentPool,
                    Purpose::InterviewRecording => return None,
                };
                Some(ApplicationPurpose {
                    purpose,
                    notice: ApplicationPurposeNotice {
                        version: notice.version,
                        sha256: notice.sha256,
                        text: notice.text,
                    },
                })
            })
            .collect(),
    }
}

fn files() -> ApplicationFiles {
    ApplicationFiles {
        accepted: vec![
            ApplicationFileType::Pdf,
            ApplicationFileType::Docx,
            ApplicationFileType::Jpeg,
            ApplicationFileType::Png,
        ],
        max_bytes: form::MAX_RESUME_BYTES,
    }
}

/// The only tax ID an application asks for in this release is the Brazilian CPF.
fn tax_id_field(kind: TaxIdKind) -> Option<ApplicationTaxIdField> {
    (kind == TaxIdKind::CPF).then(|| ApplicationTaxIdField {
        kind: ApplicationTaxIdKind::Cpf,
        label: "CPF".to_owned(),
    })
}

/// Apply for an open job.
///
/// Public: no credential. The request must carry `Origin` equal to the public origin. Every
/// `202` has the same form, whatever exists.
#[utoipa::path(
    post,
    path = "/v1/public/organizations/{organization_slug}/jobs/{job_id}/applications",
    tag = "fast-apply",
    operation_id = "submitApplication",
    params(
        ("organization_slug" = String, Path, description = "The organization's slug."),
        ("job_id" = String, Path, format = "uuid", description = "The job's ID."),
    ),
    request_body(content = ApplicationUpload, content_type = "multipart/form-data"),
    responses(
        (status = 202, description = "Accepted. The same shape in every case.", body = ApplicationReceipt),
        (status = 401, description = "Unauthenticated: the request carries an `Authorization` header.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "`notice-changed` or `form-changed`. Nothing was stored.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 413, description = "Payload Too Large.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "`validation-failed` or `unsupported-file`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate Limited: 10 applications per address per hour.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds until the limit resets."))),
        (status = 503, description = "Service Unavailable. Nothing was stored; retry later.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn submit_application(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ClientIp(ip): ClientIp,
    _: NoAuthorization,
    path: Result<Path<(String, String)>, PathRejection>,
    request: Request,
) -> Result<Response, ApiError> {
    // Before the body is read (§7.6, step 1). `Origin` was checked by the router.
    let now = state.clock.now();
    take_ip(&state, IpLimit::Application, ip, now).await?;
    let Path((slug, job_id)) = path.map_err(|_| ApiError::NotFound)?;
    let job_id = Uuid::parse_str(&job_id).map_err(|_| ApiError::NotFound)?;
    let (input, resume) = upload_parts::<ApplicationInput>(&state, request).await?;

    let organization = organization_by_slug(&state.pool, &normalize_slug(&slug))
        .await?
        .ok_or(ApiError::NotFound)?;
    let intake = intake(&state)?;
    let target = apply::Target {
        organization_slug: &slug,
        job_id: JobId::from_uuid(job_id),
        ip,
        phone_form: state.extensions.code_channel.is_configured(organization),
    };
    let receipt = apply::submit(&intake, &target, application(input)?, resume, now)
        .await
        .map_err(apply_error)?;
    if let Some(challenge_id) = receipt.code {
        spawn_delivery(&state, challenge_id, trace_id(&request_id).to_owned());
    }
    Ok(receipt_response(receipt))
}

fn receipt_response(receipt: apply::Receipt) -> Response {
    let expose = |token: Option<ats_core::auth::link_token::LinkToken>| {
        token.map(|token| token.expose().to_owned())
    };
    accepted(ApplicationReceipt {
        reference: receipt.reference,
        confirmation_token: expose(receipt.confirmation_token),
        challenge_token: expose(receipt.challenge_token),
    })
}

fn intake(state: &AppState) -> Result<apply::Intake, ApiError> {
    let store = state.storage.as_ref().map(|storage| storage.store());
    let store =
        store.ok_or_else(|| ApiError::service_unavailable("object storage is not configured"))?;
    Ok(apply::Intake {
        pool: state.pool.clone(),
        keys: state.digest_keys.clone(),
        store,
        admission: Arc::clone(&state.upload_admission),
        clock: Arc::clone(&state.clock),
        public_origin: public_origin(state).to_owned(),
        network_key: state.spam_network_key.clone(),
    })
}

async fn upload_parts<T: DeserializeOwned>(
    state: &AppState,
    request: Request,
) -> Result<(T, apply::Resume), ApiError> {
    let multipart =
        Multipart::from_request(request, state)
            .await
            .map_err(|error: MultipartRejection| {
                if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
                    ApiError::PayloadTooLarge
                } else {
                    ApiError::UnsupportedMediaType
                }
            })?;
    read_parts(multipart).await
}

/// The form of the talent pool behind a career site's button.
///
/// Public: no credential. A site that is not published, whose published revision has no
/// `talent_pool_cta` block, or whose unit is archived, an unknown site, and an unknown
/// organization all get the same `404`.
#[utoipa::path(
    get,
    path = "/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}/talent-pool-form",
    tag = "fast-apply",
    operation_id = "getTalentPoolForm",
    params(
        ("organization_slug" = String, Path, description = "The organization's slug."),
        ("career_site_slug" = String, Path, description = "The career site's slug."),
        ("locale" = Option<JobLanguageName>, Query, description = "The notices' language. en-US when absent."),
    ),
    responses(
        (status = 200, description = "The form.", body = TalentPoolForm),
        (status = 404, description = "Not Found: the same answer whatever the cause.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_talent_pool_form(
    State(state): State<AppState>,
    path: Result<Path<(String, String)>, PathRejection>,
    query: Result<Query<FormQuery>, QueryRejection>,
) -> Result<Response, PublicRouteError> {
    let Path((slug, site_slug)) = path.map_err(|_| PublicRouteError::NotFound)?;
    let origin = state.auth.public_origin.as_deref().unwrap_or_default();
    let found = talent_pool::form(
        &state.pool,
        &state.digest_keys,
        origin,
        &slug,
        &site_slug,
        notice_locale(query),
    )
    .await?;
    let form = TalentPoolForm {
        form_revision: found.form_revision,
        privacy: privacy(Shown {
            controller_display_name: found.controller_display_name,
            privacy_contact_email: found.privacy_contact_email,
            pack: found.privacy_pack,
            privacy_notice: found.privacy_notice,
            purposes: found.purposes,
        }),
        files: files(),
    };
    let mut response = (StatusCode::OK, Json(form)).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// Join a unit's talent pool, without a job.
///
/// Public: no credential. The request must carry `Origin` equal to the public origin. Every
/// `202` has the same form, whatever exists.
#[utoipa::path(
    post,
    path = "/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}/talent-pool-submissions",
    tag = "fast-apply",
    operation_id = "submitToTalentPool",
    params(
        ("organization_slug" = String, Path, description = "The organization's slug."),
        ("career_site_slug" = String, Path, description = "The career site's slug."),
    ),
    request_body(content = TalentPoolUpload, content_type = "multipart/form-data"),
    responses(
        (status = 202, description = "Accepted. The same shape in every case.", body = ApplicationReceipt),
        (status = 401, description = "Unauthenticated: the request carries an `Authorization` header.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "`notice-changed` or `form-changed`. Nothing was stored.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 413, description = "Payload Too Large.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "`validation-failed` or `unsupported-file`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate Limited: 10 applications per address per hour.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds until the limit resets."))),
        (status = 503, description = "Service Unavailable. Nothing was stored; retry later.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn submit_to_talent_pool(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    _: NoAuthorization,
    path: Result<Path<(String, String)>, PathRejection>,
    request: Request,
) -> Result<Response, ApiError> {
    // Before the body is read, as an application is; the two share the address's limit.
    let now = state.clock.now();
    take_ip(&state, IpLimit::Application, ip, now).await?;
    let Path((slug, site_slug)) = path.map_err(|_| ApiError::NotFound)?;
    let (input, resume) = upload_parts::<TalentPoolInput>(&state, request).await?;
    let target = talent_pool::Target {
        organization_slug: &slug,
        career_site_slug: &site_slug,
        ip,
    };
    let receipt = talent_pool::submit(
        &intake(&state)?,
        &target,
        talent_pool_application(input),
        resume,
        now,
    )
    .await
    .map_err(apply_error)?;
    Ok(receipt_response(receipt))
}

fn talent_pool_application(input: TalentPoolInput) -> apply::Application {
    apply::Application {
        full_name: input.full_name,
        email: Some(input.email),
        phone: input.phone,
        phone_country_code: input.phone_country_code,
        linkedin_url: input.linkedin_url,
        tax_id: None,
        locale: locale(input.locale),
        form_revision: input.form_revision,
        answers: Vec::new(),
        consents: ticked(input.consents),
        notice_version: input.privacy_notice.version,
        notice_sha256: input.privacy_notice.sha256,
        utm_source: None,
        referral_code: None,
        honeypot: !input.website.is_empty(),
    }
}

fn locale(name: JobLanguageName) -> NoticeLocale {
    match name {
        JobLanguageName::EnUs => NoticeLocale::EnUs,
        JobLanguageName::PtBr => NoticeLocale::PtBr,
    }
}

fn ticked(consents: Vec<ApplicationConsentChoice>) -> Vec<Ticked> {
    consents
        .into_iter()
        .map(|consent| Ticked {
            purpose: match consent.purpose {
                ApplicationConsentPurpose::AiScoring => Purpose::AiScoring,
                ApplicationConsentPurpose::TalentPool => Purpose::TalentPool,
            },
            notice_version: consent.notice_version,
            notice_sha256: consent.notice_sha256,
        })
        .collect()
}

fn notice_locale(query: Result<Query<FormQuery>, QueryRejection>) -> NoticeLocale {
    query
        .ok()
        .and_then(|Query(query)| query.locale)
        .and_then(|locale| NoticeLocale::parse(&locale))
        .unwrap_or(NoticeLocale::EnUs)
}

/// Send a new code for a phone submission.
///
/// Public: no credential. The answer has the same form whether or not a code is sent.
#[utoipa::path(
    post,
    path = "/v1/public/organizations/{organization_slug}/application-codes",
    tag = "fast-apply",
    operation_id = "requestApplicationCode",
    params(("organization_slug" = String, Path, description = "The organization's slug.")),
    request_body = ApplicationCodeRequest,
    responses(
        (status = 202, description = "Accepted. The same shape in every case.", body = ApplicationCodeChallenge),
        (status = 401, description = "Unauthenticated: the request carries an `Authorization` header.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate Limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds until the limit resets."))),
    ),
)]
pub async fn request_application_code(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ClientIp(ip): ClientIp,
    _: NoAuthorization,
    Path(slug): Path<String>,
    ApiJson(request): ApiJson<ApplicationCodeRequest>,
) -> Result<Response, ApiError> {
    let now = state.clock.now();
    take_ip(&state, IpLimit::CodeRequest, ip, now).await?;
    let organization = organization_by_slug(&state.pool, &normalize_slug(&slug)).await?;
    let token = match organization {
        Some(organization) => {
            let requested =
                codes::resend(&state.pool, organization, &request.confirmation_token, now).await?;
            if let Some(challenge_id) = requested.challenge_id() {
                spawn_delivery(&state, challenge_id, trace_id(&request_id).to_owned());
            }
            requested.token().expose().to_owned()
        }
        None => ats_core::auth::link_token::LinkToken::generate()
            .expose()
            .to_owned(),
    };
    Ok(accepted(ApplicationCodeChallenge {
        challenge_token: token,
    }))
}

async fn take_ip(
    state: &AppState,
    limit: IpLimit,
    ip: std::net::IpAddr,
    now: jiff::Timestamp,
) -> Result<(), ApiError> {
    apply::take_ip(&state.pool, limit, ip, now)
        .await?
        .map_err(|retry_after| ApiError::RateLimited { retry_after })
}

fn accepted(body: impl serde::Serialize) -> Response {
    let mut response = (StatusCode::ACCEPTED, Json(body)).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn invalid(pointer: &str, code: &'static str, message: &'static str) -> ApiError {
    ApiError::Validation(vec![FieldError::with_code(pointer, code, message)])
}

/// Exactly one `application` part (JSON) and one `resume` part (the file).
async fn read_parts<T: DeserializeOwned>(
    mut multipart: Multipart,
) -> Result<(T, apply::Resume), ApiError> {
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
            "Send one `application` part and one `resume` part.",
        )
    };
    let mut input = None;
    let mut resume = None;
    while let Some(field) = multipart.next_field().await.map_err(failed)? {
        match field.name() {
            Some("application") if input.is_none() => {
                let bytes = field.bytes().await.map_err(failed)?;
                input = Some(serde_json::from_slice::<T>(&bytes).map_err(|_| {
                    invalid(
                        "/application",
                        "application.invalid",
                        "Send the application as JSON.",
                    )
                })?);
            }
            Some("resume") if resume.is_none() => {
                let file_name = field.file_name().map(str::to_owned);
                let bytes = field.bytes().await.map_err(failed)?.into();
                resume = Some(apply::Resume { bytes, file_name });
            }
            _ => return Err(parts()),
        }
    }
    input.zip(resume).ok_or_else(parts)
}

fn application(input: ApplicationInput) -> Result<apply::Application, ApiError> {
    Ok(apply::Application {
        full_name: input.full_name,
        email: input.email,
        phone: input.phone,
        phone_country_code: input.phone_country_code,
        linkedin_url: input.linkedin_url,
        tax_id: input.tax_id,
        locale: locale(input.locale),
        form_revision: input.form_revision,
        answers: input
            .knockout_answers
            .into_iter()
            .map(|answer| {
                let value = match answer.answer {
                    KnockoutAnswerValue::Yes => DisqualifyingAnswer::Yes,
                    KnockoutAnswerValue::No => DisqualifyingAnswer::No,
                };
                (answer.question_id, value)
            })
            .collect(),
        consents: ticked(input.consents),
        notice_version: input.privacy_notice.version,
        notice_sha256: input.privacy_notice.sha256,
        utm_source: input.utm_source,
        referral_code: input.referral_code,
        honeypot: !input.website.is_empty(),
    })
}

fn apply_error(error: ApplyError) -> ApiError {
    match error {
        ApplyError::NotFound => ApiError::NotFound,
        ApplyError::NoticeChanged => ApiError::NoticeChanged,
        ApplyError::FormChanged => ApiError::FormChanged,
        ApplyError::Invalid(issues) => ApiError::Validation(
            issues
                .into_iter()
                .map(|issue| FieldError::with_code(issue.pointer, issue.code, issue.message))
                .collect(),
        ),
        ApplyError::UnsupportedFile => ApiError::UnsupportedFile,
        ApplyError::FileTooLarge => ApiError::ResumeTooLarge,
        ApplyError::Busy => ApiError::service_unavailable("the upload limit is full"),
        ApplyError::Db(error) => error.into(),
        ApplyError::Storage(error) => error.into(),
        ApplyError::Task => ApiError::service_unavailable("the upload did not finish"),
    }
}
