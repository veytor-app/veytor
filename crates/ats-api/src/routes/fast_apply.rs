//! Fast Apply (career-site-and-fast-apply §7.6). Public routes: no credential, in the
//! `AuthContext` allowlist, and every way of finding nothing is the public job pages' `404`.

use ats_core::country_packs::TaxIdKind;
use ats_core::country_packs::privacy::{NoticeLocale, Purpose};
use ats_core::fast_apply::form;
use ats_core::ids::JobId;
use axum::Json;
use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use uuid::Uuid;

use crate::app::AppState;
use crate::error::ProblemDetails;
use crate::fast_apply_contract::{
    ApplicationConsentPurpose, ApplicationController, ApplicationFileType, ApplicationFiles,
    ApplicationForm, ApplicationFormJob, ApplicationFormQuestion, ApplicationPrivacy,
    ApplicationPrivacyNotice, ApplicationPurpose, ApplicationPurposeNotice, ApplicationTaxIdField,
    ApplicationTaxIdKind,
};
use crate::routes::jobs::JobLanguageName;
use crate::routes::public_jobs::PublicRouteError;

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
    let locale = query
        .ok()
        .and_then(|Query(query)| query.locale)
        .and_then(|locale| NoticeLocale::parse(&locale))
        .unwrap_or(NoticeLocale::EnUs);
    let origin = state.auth.public_origin.as_deref().unwrap_or_default();
    let found = form::get(&state.pool, &state.digest_keys, origin, &slug, id, locale).await?;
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
        privacy: ApplicationPrivacy {
            controller: ApplicationController {
                display_name: found.controller_display_name,
                privacy_contact_email: found.privacy_contact_email,
            },
            privacy_notice: ApplicationPrivacyNotice {
                pack: found.privacy_pack.to_owned(),
                version: found.privacy_notice.version,
                sha256: found.privacy_notice.sha256,
                text: found.privacy_notice.text,
            },
            purposes: found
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
        },
        files: ApplicationFiles {
            accepted: vec![
                ApplicationFileType::Pdf,
                ApplicationFileType::Docx,
                ApplicationFileType::Jpeg,
                ApplicationFileType::Png,
            ],
            max_bytes: form::MAX_RESUME_BYTES,
        },
    }
}

/// The only tax ID an application asks for in this release is the Brazilian CPF.
fn tax_id_field(kind: TaxIdKind) -> Option<ApplicationTaxIdField> {
    (kind == TaxIdKind::CPF).then(|| ApplicationTaxIdField {
        kind: ApplicationTaxIdKind::Cpf,
        label: "CPF".to_owned(),
    })
}
