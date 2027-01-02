//! The OpenAPI 3.1 document (spec §5.4).
//!
//! Routes are registered only through [`documented_routes`], which takes `utoipa-axum`
//! `routes!(handler)` items: each one adds the handler to the router and its `#[utoipa::path]`
//! operation to the document in the same step, so a route cannot be served without appearing in
//! the document. [`to_json`] renders the document canonically: sorted keys, two-space
//! indentation, a trailing newline, and nothing taken from the environment, the clock, or the
//! build. `ats-api openapi` prints it, `GET /openapi.json` serves it, and a test compares it with
//! the committed `openapi/openapi.json`.

use std::sync::OnceLock;

use axum::Router;
use axum::http::HeaderValue;
use axum::http::header::CONTENT_TYPE;
use axum::response::{IntoResponse, Response};
use serde_json::Value;
use utoipa::OpenApi;
use utoipa::openapi::path::Operation;
use utoipa::openapi::{ContentBuilder, Ref, ResponseBuilder};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::app::AppState;
use axum::extract::DefaultBodyLimit;
use axum::middleware::map_response;
use utoipa_axum::router::UtoipaMethodRouterExt;

use crate::error::{PROBLEM_JSON, ProblemDetails};
use crate::health;
use crate::routes::{
    ai_audit_logs, analytics, api_keys, application_submissions, assessment_runner, assessments,
    audit_logs, auth, booking_page, business_units, calendar_connection, candidate_exports,
    candidates, career_site, code_channel, compliance_exports, countries, erasure, fast_apply,
    files, fit, gate_proposals, imports, inbound_email, interviews, invitations, job_workflow,
    jobs, license, llm_credentials, match_settings, mcp_keys, messaging_accounts, offer_page,
    offers, organization, password_reset, phone_enrollment, pipeline, portal, portal_applications,
    portal_codes, privacy_requests, public_jobs, recorded_requests, recovery_code, rediscovery,
    referral_links, resumes, roles, scheduling, scheduling_links, scorecards, screening_page,
    screening_questions, screening_sessions, screening_webhooks, spam_clusters, sso, staff_intake,
    submission_erasure, talent_pool, users, webhooks,
};

/// The fixed parts of the document. The version is the API contract's version, written here by
/// hand, so that a build never changes the document by itself.
#[derive(OpenApi)]
#[openapi(
    info(
        title = "Veytor API",
        version = "1.1.0",
        description = "The Veytor HTTP API. Every error response is RFC 7807 Problem Details \
                       (`application/problem+json`).",
        license(name = "AGPL-3.0-only", identifier = "AGPL-3.0-only"),
    ),
    components(schemas(
        ProblemDetails,
        job_workflow::WithdrawRequest,
        invitations::ResendInvitation
    )),
    tags(
        (name = "health", description = "Liveness and readiness probes."),
        (name = "meta", description = "The API's own description."),
        (name = "files", description = "File downloads through signed URLs."),
        (name = "auth", description = "Sign-in, sign-out, and the signed-in user."),
        (name = "countries", description = "Country reference data: packs, regional defaults, tax ID kinds, and privacy profiles."),
        (name = "organization", description = "The caller's organization."),
        (name = "business-units", description = "Business units: subsidiaries, country offices, and external clients."),
        (name = "candidates", description = "Candidate records of a business unit, with retention dates from the effective privacy profile."),
        (name = "public-jobs", description = "Public job pages: the open jobs of an organization, with no credential."),
        (name = "jobs", description = "Job requisitions of a business unit: drafts, content, and openings."),
        (name = "license", description = "The license status of the organization."),
        (name = "offers", description = "Offers of employment and their human approval gate."),
        (name = "scheduling", description = "Interview scheduling: the candidate's booking page."),
        (name = "recorded-interviews", description = "Interview transcripts, recordings and keyword search."),
        (name = "interview-room", description = "The candidate's AI interview room, opened by an invitation link."),
        (name = "roles", description = "The built-in roles and the role matrix."),
        (name = "api-keys", description = "Management of an organization's API keys."),
        (name = "team", description = "Invitations, users, roles, and business unit memberships."),
        (name = "portal", description = "The candidate privacy portal: sign-in by magic link, the candidate's overview, and consent with receipts."),
        (name = "privacy", description = "The compliance audit trail, the hash-chained AI audit log, and the privacy registers."),
        (name = "messaging", description = "The organization's messaging channel accounts (WhatsApp, SMS) and their write-only provider secrets."),
        (name = "assessments", description = "Assessment templates and a job's ideal DISC profile."),
        (name = "screening", description = "Asynchronous screening: a job's screening questions."),
        (name = "llm-credentials", description = "The organization's own LLM provider configuration and key (bring your own key)."),
    ),
)]
struct ApiDoc;

/// The recorded interview and interview room routes. A function of their own, never inlined:
/// a debug build holds one stack slot per registered route, and one function with every
/// route overflows the 2 MiB stack of a test thread.
#[inline(never)]
fn interview_routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(
            routes!(interviews::create_copilot_interview)
                .layer(DefaultBodyLimit::max(interviews::MAX_UPLOAD_BODY_BYTES)),
        )
        .routes(routes!(interviews::room::invite))
        .routes(routes!(interviews::room::resend))
        .routes(routes!(interviews::room::cancel))
        .routes(routes!(interviews::room::attempts))
        .routes(routes!(interviews::room::open))
        .routes(routes!(interviews::room::consent))
        .routes(routes!(interviews::room::opt_out))
        .routes(routes!(interviews::room::start))
        .routes(
            routes!(interviews::room::answer)
                .layer(DefaultBodyLimit::max(8 * 1024 * 1024 + 64 * 1024)),
        )
        .routes(routes!(interviews::room::end))
        .routes(routes!(interviews::room::recording))
        .routes(routes!(interviews::list_recorded_interviews))
        .routes(routes!(
            interviews::get_recorded_interview,
            interviews::delete_recorded_interview
        ))
        .routes(routes!(interviews::set_interview_speakers))
        .routes(routes!(
            interviews::synthesis::request_interview_synthesis,
            interviews::synthesis::get_interview_synthesis
        ))
        .routes(routes!(interviews::get_interview_transcript))
        .routes(routes!(
            interviews::get_interview_recording,
            interviews::put_interview_recording,
            interviews::delete_interview_recording
        ))
}

/// Every route the API serves, each with its operation in the document.
fn documented_routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::with_openapi(ApiDoc::openapi())
        .routes(routes!(health::healthz))
        .routes(routes!(health::readyz))
        .routes(routes!(openapi_json))
        .routes(routes!(files::download_file))
        .routes(routes!(interviews::download_export_interview_recording))
        .routes(routes!(talent_pool::search_talent_pool))
        .routes(routes!(talent_pool::lookup_talent_by_key))
        .routes(routes!(talent_pool::search_talent_pool_in_plain_words))
        .routes(routes!(rediscovery::get_job_rediscovery))
        .routes(routes!(rediscovery::get_rediscovery_add_plan))
        .routes(routes!(rediscovery::add_rediscovery_suggestion))
        .routes(routes!(rediscovery::dismiss_rediscovery_suggestion))
        .routes(routes!(auth::create_session))
        .routes(routes!(auth::delete_current_session))
        .routes(routes!(auth::get_me))
        .routes(routes!(auth::get_edition))
        .routes(routes!(sso::start::start_sign_in))
        .routes(routes!(sso::callback::finish_sign_in))
        .routes(routes!(calendar_connection::authorize_calendar_connection))
        .routes(routes!(
            calendar_connection::get_my_calendar_connection,
            calendar_connection::disconnect_my_calendar
        ))
        .routes(routes!(
            calendar_connection::complete_calendar_authorization
        ))
        .routes(routes!(calendar_connection::disconnect_user_calendar))
        .routes(routes!(
            sso::get_configuration,
            sso::put_configuration,
            sso::delete_configuration
        ))
        .routes(routes!(password_reset::change_password))
        .routes(routes!(password_reset::request_password_reset))
        .routes(routes!(password_reset::confirm_password_reset))
        .routes(routes!(countries::list_countries))
        .routes(routes!(countries::get_country_privacy_profile))
        .routes(routes!(countries::get_country_job_profile))
        .routes(routes!(
            organization::get_organization,
            organization::update_organization
        ))
        .routes(routes!(
            business_units::list_business_units,
            business_units::create_business_unit
        ))
        .routes(routes!(
            business_units::get_business_unit,
            business_units::update_business_unit
        ))
        .routes(routes!(business_units::archive_business_unit))
        .routes(routes!(business_units::unarchive_business_unit))
        .routes(routes!(business_units::list_business_unit_members))
        .routes(routes!(
            candidates::list_candidates,
            candidates::create_candidate
        ))
        .routes(routes!(
            candidates::get_candidate,
            candidates::update_candidate
        ))
        .routes(routes!(candidates::record_privacy_notice))
        .routes(routes!(phone_enrollment::enroll_candidate_phone))
        .routes(routes!(recovery_code::send_candidate_recovery_code))
        .routes(routes!(analytics::get_analytics_dashboard))
        .routes(routes!(analytics::get_analytics_drilldown))
        .routes(routes!(jobs::list_jobs, jobs::create_job))
        .routes(routes!(jobs::get_job, jobs::update_job))
        .routes(routes!(
            pipeline::list_pipeline_stages,
            pipeline::create_pipeline_stage
        ))
        .routes(routes!(
            match_settings::get_match_settings,
            match_settings::update_match_settings
        ))
        .routes(routes!(match_settings::get_job_ranking))
        .routes(routes!(pipeline::update_pipeline_stage))
        .routes(routes!(pipeline::archive_pipeline_stage))
        .routes(routes!(pipeline::get_pipeline_board))
        .routes(routes!(pipeline::get_pipeline_events))
        .routes(routes!(
            pipeline::list_pipeline_applications,
            pipeline::create_pipeline_application
        ))
        .routes(routes!(pipeline::get_pipeline_application))
        .routes(routes!(fit::get_application_fit))
        .routes(routes!(fit::evaluate_application_fit))
        .routes(routes!(pipeline::list_candidate_applications))
        .routes(routes!(pipeline::move_pipeline_application))
        .routes(routes!(pipeline::move_pipeline_applications))
        .routes(routes!(scorecards::get_template, scorecards::put_template))
        .routes(routes!(scorecards::set_panel))
        .routes(routes!(scorecards::get_scorecards))
        .routes(routes!(scorecards::submit_scorecard))
        .routes(routes!(scorecards::list_scorecard_requests))
        .routes(routes!(
            assessments::list_assessment_templates,
            assessments::create_assessment_template
        ))
        .routes(routes!(
            assessments::get_assessment_template,
            assessments::update_assessment_template
        ))
        .routes(routes!(assessments::archive_assessment_template))
        .routes(routes!(assessments::get_disc_instrument))
        .routes(routes!(
            assessments::put_ideal_disc_profile,
            assessments::delete_ideal_disc_profile
        ))
        .merge(interview_routes())
        .routes(routes!(jobs::replace_job_openings))
        .routes(routes!(jobs::set_job_valid_through))
        .routes(routes!(jobs::architect_job))
        .routes(routes!(
            career_site::get_career_site_settings,
            career_site::update_career_site_settings
        ))
        .routes(routes!(
            career_site::list_career_site_revisions,
            career_site::save_career_site_revision
        ))
        .routes(routes!(career_site::get_career_site_revision))
        .routes(routes!(career_site::generate_career_site_revision))
        .routes(routes!(career_site::publish_career_site_revision))
        .routes(routes!(career_site::list_career_site_inspirations))
        .routes(routes!(career_site::list_public_career_sites))
        .routes(routes!(career_site::get_public_career_site))
        .routes(routes!(public_jobs::list_public_jobs))
        .routes(routes!(public_jobs::get_public_job))
        .routes(routes!(
            offers::create_offer,
            offers::list_application_offers
        ))
        .routes(routes!(offers::list_offers))
        .routes(routes!(offers::get_offer, offers::update_offer))
        .routes(routes!(offers::submit_offer))
        .routes(routes!(offers::recall_offer))
        .routes(routes!(offers::approve_offer))
        .routes(routes!(offers::reject_offer))
        .routes(routes!(offers::reopen_offer))
        .routes(routes!(offers::withdraw_offer))
        .routes(routes!(offers::send_offer))
        .routes(routes!(offers::resend_offer))
        .routes(routes!(offers::share_offer))
        .routes(routes!(booking_page::get_scheduling_state))
        .routes(routes!(booking_page::list_scheduling_slots))
        .routes(routes!(booking_page::book_scheduling_slot))
        .routes(routes!(booking_page::reschedule_scheduling_booking))
        .routes(routes!(booking_page::cancel_scheduling_booking))
        .routes(routes!(booking_page::get_scheduling_calendar_file))
        .routes(routes!(scheduling_links::cancel_interview))
        .routes(routes!(scheduling_links::list_my_interviews))
        .routes(routes!(
            scheduling_links::create_scheduling_link,
            scheduling_links::list_scheduling_links
        ))
        .routes(routes!(scheduling_links::resend_scheduling_link))
        .routes(routes!(scheduling_links::share_scheduling_link))
        .routes(routes!(scheduling_links::cancel_scheduling_link))
        .routes(routes!(scheduling_links::list_application_interviews))
        .routes(routes!(offer_page::get_current_offer))
        .routes(routes!(offer_page::accept_current_offer))
        .routes(routes!(offer_page::decline_current_offer))
        .routes(routes!(offers::list_my_offer_approvals))
        .routes(routes!(public_jobs::get_job_feed))
        .routes(routes!(spam_clusters::list_spam_clusters))
        .routes(routes!(spam_clusters::get_spam_cluster))
        .routes(routes!(spam_clusters::review_spam_cluster))
        .routes(routes!(spam_clusters::get_job_spam_summary))
        .routes(routes!(referral_links::create_referral_link))
        .routes(routes!(referral_links::list_referral_links))
        .routes(routes!(
            scheduling::get_my_scheduling_preferences,
            scheduling::put_my_scheduling_preferences
        ))
        .routes(routes!(
            scheduling::list_interviewer_pools,
            scheduling::create_interviewer_pool
        ))
        .routes(routes!(
            scheduling::get_interviewer_pool,
            scheduling::update_interviewer_pool
        ))
        .routes(routes!(scheduling::archive_interviewer_pool))
        .routes(routes!(scheduling::get_interviewer_pool_availability))
        .routes(routes!(fast_apply::get_application_form))
        .routes(
            routes!(fast_apply::submit_application).layer(DefaultBodyLimit::max(
                fast_apply::MAX_APPLICATION_BODY_BYTES,
            )),
        )
        .routes(routes!(fast_apply::request_application_code))
        .routes(routes!(fast_apply::get_talent_pool_form))
        .routes(
            routes!(fast_apply::submit_to_talent_pool).layer(DefaultBodyLimit::max(
                fast_apply::MAX_APPLICATION_BODY_BYTES,
            )),
        )
        .routes(routes!(job_workflow::submit_job))
        .routes(routes!(job_workflow::withdraw_job))
        .routes(routes!(job_workflow::approve_job))
        .routes(routes!(job_workflow::reject_job))
        .routes(routes!(job_workflow::unpublish_job))
        .routes(routes!(job_workflow::close_job))
        .routes(routes!(job_workflow::list_job_approvals))
        .routes(routes!(job_workflow::fill_job_opening))
        .routes(routes!(job_workflow::cancel_job_opening))
        .routes(routes!(job_workflow::reopen_job_opening))
        .routes(routes!(roles::get_roles))
        .routes(routes!(license::get_license))
        .routes(routes!(
            invitations::list_invitations,
            invitations::create_invitation
        ))
        .routes(routes!(invitations::resend_invitation))
        .routes(routes!(invitations::revoke_invitation))
        .routes(routes!(invitations::look_up_invitation))
        .routes(routes!(invitations::accept_invitation))
        .routes(routes!(api_keys::list_api_keys, api_keys::create_api_key))
        .routes(routes!(api_keys::revoke_api_key))
        .routes(routes!(
            mcp_keys::list_my_mcp_keys,
            mcp_keys::create_mcp_key
        ))
        .routes(routes!(mcp_keys::revoke_my_mcp_key))
        .routes(routes!(mcp_keys::list_mcp_keys))
        .routes(routes!(mcp_keys::revoke_mcp_key))
        .routes(routes!(crate::mcp::transport::mcp))
        .routes(routes!(gate_proposals::list_my_gate_proposals))
        .routes(routes!(gate_proposals::confirm_gate_proposal))
        .routes(routes!(gate_proposals::cancel_gate_proposal))
        .routes(routes!(
            webhooks::list_webhook_endpoints,
            webhooks::create_webhook_endpoint
        ))
        .routes(routes!(
            webhooks::get_webhook_endpoint,
            webhooks::update_webhook_endpoint,
            webhooks::delete_webhook_endpoint
        ))
        .routes(routes!(webhooks::rotate_webhook_secret))
        .routes(routes!(webhooks::test_webhook_endpoint))
        .routes(routes!(webhooks::list_webhook_deliveries))
        .routes(routes!(webhooks::redeliver_webhook))
        .routes(routes!(users::list_users))
        .routes(routes!(users::update_user))
        .routes(routes!(users::replace_user_memberships))
        .routes(routes!(users::deactivate_user))
        .routes(routes!(users::reactivate_user))
        .routes(routes!(portal::request_portal_link))
        .routes(routes!(portal::create_portal_session))
        .routes(routes!(portal_codes::get_portal_capabilities))
        .routes(routes!(portal_codes::request_portal_code))
        .routes(routes!(portal_codes::verify_portal_code))
        .routes(routes!(portal_codes::recover_portal_code))
        .routes(routes!(portal_codes::select_portal_code_unit))
        .routes(routes!(portal::delete_current_portal_session))
        .routes(routes!(
            application_submissions::redeem_application_confirmation
        ))
        .routes(routes!(
            application_submissions::list_application_submissions
        ))
        .routes(routes!(
            application_submissions::confirm_application_submission
        ))
        .routes(routes!(portal::get_portal_me))
        .routes(routes!(portal::list_portal_ai_evaluations))
        .routes(routes!(portal_applications::list_portal_applications))
        .routes(routes!(portal::put_portal_consent))
        .routes(routes!(portal::get_portal_consent_receipt))
        .routes(routes!(audit_logs::list_audit_logs))
        .routes(routes!(ai_audit_logs::list_ai_audit_logs))
        .routes(routes!(ai_audit_logs::verify_ai_audit_logs))
        .routes(routes!(compliance_exports::create_compliance_export))
        .routes(routes!(privacy_requests::create_portal_request))
        .routes(routes!(privacy_requests::get_portal_request))
        .routes(routes!(privacy_requests::list_unit_requests))
        .routes(routes!(privacy_requests::list_requests))
        .routes(routes!(privacy_requests::resolve_request))
        .routes(routes!(submission_erasure::erase_application_submissions))
        .routes(routes!(
            staff_intake::get_confirmation_emails,
            staff_intake::update_confirmation_emails
        ))
        .routes(routes!(staff_intake::get_job_intake_drops))
        .routes(routes!(staff_intake::list_candidate_documents))
        .routes(routes!(staff_intake::download_candidate_document))
        .routes(
            routes!(resumes::upload_candidate_document)
                .layer(DefaultBodyLimit::max(resumes::MAX_UPLOAD_BODY_BYTES)),
        )
        .routes(routes!(resumes::select_resume_document))
        .routes(
            routes!(imports::create_import)
                .layer(DefaultBodyLimit::max(imports::MAX_UPLOAD_BODY_BYTES))
                .layer(map_response(imports::private_no_store)),
        )
        .routes(routes!(imports::list_imports).layer(map_response(imports::private_no_store)))
        .routes(routes!(imports::get_import).layer(map_response(imports::private_no_store)))
        .routes(
            routes!(imports::get_import_column_values)
                .layer(map_response(imports::private_no_store)),
        )
        .routes(routes!(imports::put_import_mapping).layer(map_response(imports::private_no_store)))
        .routes(routes!(imports::commit_import).layer(map_response(imports::private_no_store)))
        .routes(routes!(imports::cancel_import).layer(map_response(imports::private_no_store)))
        .routes(routes!(imports::list_import_rows).layer(map_response(imports::private_no_store)))
        .routes(
            routes!(imports::download_import_errors).layer(map_response(imports::private_no_store)),
        )
        .routes(routes!(inbound_email::review_candidate_document))
        .routes(
            routes!(inbound_email::receive_inbound_email)
                .layer(DefaultBodyLimit::max(inbound_email::MAX_MESSAGE_BYTES)),
        )
        .routes(routes!(
            resumes::list_resume_parses,
            resumes::create_resume_parse
        ))
        .routes(routes!(resumes::get_resume_parse))
        .routes(routes!(recorded_requests::identity_check))
        .routes(routes!(recorded_requests::record_request))
        .routes(routes!(recorded_requests::record_withdrawal))
        .routes(routes!(code_channel::get_code_channel))
        .routes(routes!(code_channel::put_code_channel))
        .routes(routes!(code_channel::put_code_channel_today))
        .routes(routes!(recorded_requests::confirm_portal_request))
        .routes(routes!(candidate_exports::portal_export))
        .routes(routes!(candidate_exports::staff_export))
        .routes(routes!(erasure::portal_erasure))
        .routes(routes!(erasure::staff_erasure))
        .routes(routes!(
            llm_credentials::get_llm_credentials,
            llm_credentials::put_llm_credentials,
            llm_credentials::delete_llm_credentials
        ))
        .routes(routes!(
            messaging_accounts::list_messaging_accounts,
            messaging_accounts::create_messaging_account
        ))
        .routes(routes!(messaging_accounts::update_messaging_account))
        .routes(routes!(messaging_accounts::disable_messaging_account))
        .routes(routes!(screening_webhooks::verify_whatsapp_webhook))
        .routes(
            routes!(screening_webhooks::receive_whatsapp_webhook).layer(DefaultBodyLimit::max(
                screening_webhooks::MAX_WHATSAPP_BODY_BYTES,
            )),
        )
        .routes(routes!(
            screening_questions::get_screening_questions,
            screening_questions::put_screening_questions
        ))
        .routes(routes!(screening_page::get_current_screening))
        .routes(routes!(assessment_runner::current))
        .routes(routes!(assessment_runner::submit_status))
        .routes(routes!(assessment_runner::start))
        .routes(routes!(assessment_runner::save))
        .routes(routes!(assessment_runner::submit))
        .routes(routes!(crate::routes::assessment_submissions::detail))
        .routes(routes!(crate::routes::assessment_submissions::resend))
        .routes(routes!(crate::routes::assessment_submissions::share))
        .routes(routes!(crate::routes::assessment_submissions::cancel))
        .routes(routes!(crate::routes::assessment_submissions::void))
        .routes(routes!(
            crate::routes::assessment_submissions::list,
            crate::routes::assessment_submissions::send
        ))
        .routes(routes!(screening_sessions::list_screening_channels))
        .routes(routes!(
            screening_sessions::start_screening,
            screening_sessions::list_screening_sessions
        ))
        .routes(routes!(screening_sessions::get_screening_session))
        .routes(routes!(screening_sessions::get_screening_audio))
        .routes(routes!(screening_sessions::cancel_screening_session))
        .routes(routes!(screening_sessions::confirm_screening_recipient))
}

/// The API's routes, before state and the cross-cutting layers.
pub fn routes() -> Router<AppState> {
    // The careers pages are pages, not API operations: they are not in the document.
    documented_routes()
        .split_for_parts()
        .0
        .merge(crate::routes::ssr_careers::routes())
}

/// The OpenAPI metadata registered with [`routes`].
pub fn served_document() -> utoipa::openapi::OpenApi {
    documented_routes().split_for_parts().1
}

/// The OpenAPI document of [`routes`].
pub fn document() -> utoipa::openapi::OpenApi {
    let mut document = served_document();
    crate::assessment_contract::cache_headers(&mut document);
    ats_core::career_site::document::close_block_variants(
        document
            .components
            .as_mut()
            .and_then(|components| components.schemas.get_mut("CareerSiteBlock"))
            .expect("career site blocks"),
    );
    // Both settings are optional individually, but an empty patch is invalid.
    let patch = &mut document.components.as_mut().expect("schemas").schemas;
    let Some(utoipa::openapi::RefOr::T(utoipa::openapi::Schema::Object(object))) =
        patch.get_mut("UpdateOrganization")
    else {
        unreachable!("organization patch schema is an object");
    };
    object.min_properties = Some(1);
    document.merge(crate::pipeline_contract::document());
    crate::pipeline_contract::enforce_automation_input_schema(&mut document);
    crate::offer_contract::add_to(&mut document);
    crate::resume_matching_contract::add_to(&mut document);
    crate::talent_pool_contract::add_to(&mut document);
    crate::import_contract::add_to(&mut document);
    for item in document.paths.paths.values_mut() {
        for operation in [
            &mut item.get,
            &mut item.put,
            &mut item.post,
            &mut item.delete,
            &mut item.options,
            &mut item.head,
            &mut item.patch,
            &mut item.trace,
        ]
        .into_iter()
        .flatten()
        {
            add_internal_error(operation);
        }
    }
    use utoipa::openapi::security::{ApiKey, ApiKeyValue, SecurityScheme};
    document
        .components
        .get_or_insert_with(Default::default)
        .add_security_scheme(
            "interviewLink",
            SecurityScheme::ApiKey(ApiKey::Header(ApiKeyValue::with_description(
                "Authorization",
                "Interview <token> from the invitation fragment",
            ))),
        );
    state_membership_cap(&mut document);
    document
}

/// `PUT /v1/users/{user_id}/memberships` takes a bare array, which has no field to annotate:
/// state its cap (the one `CreateInvitation.memberships` states) on the request body schema.
fn state_membership_cap(document: &mut utoipa::openapi::OpenApi) {
    let body = document
        .paths
        .paths
        .get_mut("/v1/users/{user_id}/memberships")
        .and_then(|item| item.put.as_mut())
        .and_then(|operation| operation.request_body.as_mut())
        .and_then(|body| body.content.get_mut("application/json"))
        .and_then(|content| content.schema.as_mut());
    if let Some(utoipa::openapi::RefOr::T(utoipa::openapi::Schema::Array(array))) = body {
        array.max_items = Some(crate::routes::team::MAX_MEMBERSHIPS);
    }
}

/// Any handler can fail unexpectedly (a panic becomes a `500`), so every operation lists the
/// `500` Problem Details response. Operations list their other error responses themselves.
pub(crate) fn add_internal_error(operation: &mut Operation) {
    operation
        .responses
        .responses
        .entry("500".to_owned())
        .or_insert_with(|| {
            ResponseBuilder::new()
                .description("Internal Error: the server could not complete the request.")
                .content(
                    PROBLEM_JSON,
                    ContentBuilder::new()
                        .schema(Some(Ref::from_schema_name("ProblemDetails")))
                        .build(),
                )
                .build()
                .into()
        });
}

/// The document as canonical JSON: keys sorted at every level, a trailing newline.
pub fn to_json() -> String {
    let value = serde_json::to_value(document()).expect("the OpenAPI document always serializes");
    let mut text =
        serde_json::to_string_pretty(&sorted(value)).expect("a JSON value always serializes");
    text.push('\n');
    text
}

/// The MCP tool catalog (`tools/list`'s result) as canonical JSON, committed as
/// `openapi/mcp-tools.json` (MCP spec §7.2).
pub fn mcp_tools_json() -> String {
    let mut text = serde_json::to_string_pretty(&sorted(crate::mcp::registry::catalog()))
        .expect("a JSON value always serializes");
    text.push('\n');
    text
}

/// Rebuilds every object with its keys in sorted order, whatever map type `serde_json` uses.
fn sorted(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<_> = map.into_iter().collect();
            entries.sort_by(|(a, _), (b, _)| a.cmp(b));
            Value::Object(entries.into_iter().map(|(k, v)| (k, sorted(v))).collect())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(sorted).collect()),
        other => other,
    }
}

/// This OpenAPI document.
///
/// The same bytes as `ats-api openapi` prints and the committed `openapi/openapi.json`.
#[utoipa::path(
    get,
    path = "/openapi.json",
    tag = "meta",
    operation_id = "getOpenApiDocument",
    responses(
        (status = 200, description = "This OpenAPI 3.1 document.", body = Object, content_type = "application/json"),
    ),
)]
pub async fn openapi_json() -> Response {
    static DOCUMENT: OnceLock<String> = OnceLock::new();
    let body: &'static str = DOCUMENT.get_or_init(to_json);
    (
        [(CONTENT_TYPE, HeaderValue::from_static("application/json"))],
        body,
    )
        .into_response()
}
