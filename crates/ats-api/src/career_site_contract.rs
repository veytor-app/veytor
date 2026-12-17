//! Career site contracts made available to clients before the production handlers ship.

use ats_core::career_site::document::{
    self, CareerSiteBlock, CareerSiteDocument, CareerSiteFontPair, CareerSiteThemeMode,
};
use ats_core::ids::CareerSiteRevisionId;
use serde::{Deserialize, Serialize};
use utoipa::openapi::{RefOr, schema::Schema};
use utoipa::{IntoParams, OpenApi, PartialSchema, ToSchema};
use uuid::Uuid;

use crate::error::ProblemDetails;
use crate::routes::jobs::JobLanguageName;
use crate::routes::patch::present;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CareerSiteRevisionStatus {
    Draft,
    Published,
    Archived,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CareerSitePromptKind {
    Generate,
    Refine,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct CareerSitePromptEntry {
    pub kind: CareerSitePromptKind,
    #[schema(min_length = 1, max_length = 2000)]
    pub prompt: String,
    #[schema(value_type = String, format = "uuid")]
    pub author_user_id: Uuid,
    #[schema(format = DateTime)]
    pub at: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct CareerSitePalette {
    pub primary: String,
    pub on_primary: String,
    pub adjusted: bool,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct CareerSiteSurface {
    pub surface: String,
    pub body_text: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct CareerSiteSurfaces {
    pub light: CareerSiteSurface,
    pub dark: CareerSiteSurface,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct CareerSiteSettings {
    #[schema(required = true)]
    pub career_site_slug: Option<String>,
    #[schema(required = true, format = "uri")]
    pub public_url: Option<String>,
    #[schema(required = true, value_type = Option<String>, format = "uuid")]
    pub published_revision_id: Option<CareerSiteRevisionId>,
    #[schema(required = true, value_type = Option<String>, format = "uuid")]
    pub latest_revision_id: Option<CareerSiteRevisionId>,
    pub surfaces: CareerSiteSurfaces,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct CareerSiteRevisionMetadata {
    #[schema(value_type = String, format = "uuid")]
    pub id: CareerSiteRevisionId,
    pub status: CareerSiteRevisionStatus,
    #[schema(required = true, value_type = Option<String>, format = "uuid")]
    pub parent_revision_id: Option<CareerSiteRevisionId>,
    pub language: JobLanguageName,
    pub palette: CareerSitePalette,
    #[schema(value_type = String, format = "uuid")]
    pub created_by: Uuid,
    #[schema(format = DateTime)]
    pub created_at: String,
    #[schema(required = true, format = DateTime)]
    pub published_at: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct CareerSiteRevision {
    #[serde(flatten)]
    pub metadata: CareerSiteRevisionMetadata,
    pub document: CareerSiteDocument,
    #[serde(default)]
    #[schema(required = true, max_items = 50)]
    pub prompt_history: Vec<CareerSitePromptEntry>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct CareerSiteRevisionListItem {
    #[serde(flatten)]
    pub metadata: CareerSiteRevisionMetadata,
    /// The prompt that produced this revision. Manual saves have no prompt.
    #[schema(required = true)]
    pub prompt: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct CareerSiteRevisionPage {
    pub items: Vec<CareerSiteRevisionListItem>,
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListCareerSiteRevisions {
    pub cursor: Option<String>,
    #[param(minimum = 1, maximum = 100, default = 50)]
    pub limit: Option<u32>,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateCareerSiteSettings {
    #[schema(
        pattern = "^[a-z0-9][a-z0-9-]{1,61}[a-z0-9]$",
        min_length = 3,
        max_length = 63
    )]
    /// The slug is unique per organization. The value `jobs` is reserved.
    pub career_site_slug: String,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SaveCareerSiteRevision {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub parent_revision_id: Option<CareerSiteRevisionId>,
    pub language: JobLanguageName,
    pub document: CareerSiteDocument,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GenerateCareerSiteRevision {
    #[schema(min_length = 1, max_length = 2000)]
    pub prompt: String,
    pub language: JobLanguageName,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub parent_revision_id: Option<CareerSiteRevisionId>,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PublishCareerSiteRevision {
    /// Required. Use null before the first publication.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(required = true, value_type = Option<String>, format = "uuid")]
    pub expected_published_revision_id: Option<CareerSiteRevisionId>,
}

#[derive(Serialize, ToSchema)]
pub struct CareerSitePublishConflict<'a> {
    #[serde(flatten)]
    pub problem: ProblemDetails<'a>,
    /// Present for a stale publication expectation. Null means no publication exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub current_published_revision_id: Option<Option<CareerSiteRevisionId>>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct PublicCareerSiteListing {
    pub career_site_slug: String,
    pub display_name: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct PublicCareerSites {
    pub items: Vec<PublicCareerSiteListing>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct PublicCareerSiteTheme {
    pub theme_mode: CareerSiteThemeMode,
    pub font_pair: CareerSiteFontPair,
    /// External image URL supplied by staff. Render only as an image with no-referrer.
    #[schema(
        required = true,
        max_length = 2048,
        format = "uri",
        pattern = "^https://"
    )]
    pub logo_url: Option<String>,
    pub palette: CareerSitePalette,
    pub surfaces: CareerSiteSurfaces,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct PublicCareerSite {
    pub career_site_slug: String,
    pub display_name: String,
    pub language: JobLanguageName,
    pub theme: PublicCareerSiteTheme,
    pub blocks: Vec<CareerSiteBlock>,
    #[schema(format = DateTime)]
    pub published_at: String,
}

#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct CareerSiteJobFilters {
    /// Published career site slug. When given, the response includes the site's facets.
    pub career_site: Option<String>,
    /// ISO 3166-1 alpha-2, uppercase.
    pub country_code: Option<String>,
    pub department: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct CareerSiteJobFacets {
    pub countries: Vec<String>,
    pub departments: Vec<String>,
}

/// Public job additions previewed alongside the career site public API.
#[derive(Clone, Default, Deserialize, Serialize, ToSchema)]
pub struct CareerSiteJobFields {
    #[schema(min_length = 1, max_length = 80)]
    pub department: Option<String>,
    /// The unit's slug if it has a published career site.
    pub career_site_slug: Option<String>,
}

#[derive(Deserialize, Serialize, ToSchema)]
pub struct CareerSiteJobDepartment {
    /// Job content field. 1 to 80 characters after trimming. Null clears the department.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Option<String>, min_length = 1, max_length = 80)]
    pub department: Option<Option<String>>,
}

#[derive(Serialize, ToSchema)]
struct CareerSiteJobListFields {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    facets: Option<CareerSiteJobFacets>,
}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/career-site", tag = "career-site",
    operation_id = "getCareerSiteSettings",
    description = "Career site contract preview. Requires a user session with career_site.manage.",
    params(("business_unit_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Success.", body = CareerSiteSettings),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn get_career_site_settings() {}

#[utoipa::path(
    patch, path = "/v1/business-units/{business_unit_id}/career-site", tag = "career-site",
    operation_id = "updateCareerSiteSettings",
    description = "Career site contract preview. Requires a user session with career_site.manage.",
    params(("business_unit_id" = String, Path, format = "uuid")),
    request_body = UpdateCareerSiteSettings,
    responses(
        (status = 200, description = "Success.", body = CareerSiteSettings),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Career-site-conflict or slug already in use.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn update_career_site_settings() {}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/career-site/revisions", tag = "career-site",
    operation_id = "listCareerSiteRevisions",
    description = "Career site contract preview. Requires a user session with career_site.manage.",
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
#[allow(dead_code)] // OpenAPI declaration only.
fn list_career_site_revisions() {}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/career-site/revisions", tag = "career-site",
    operation_id = "saveCareerSiteRevision",
    description = "Career site contract preview. Requires a user session with career_site.manage.",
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
#[allow(dead_code)] // OpenAPI declaration only.
fn save_career_site_revision() {}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/career-site/revisions/{revision_id}", tag = "career-site",
    operation_id = "getCareerSiteRevision",
    description = "Career site contract preview. Requires a user session with career_site.manage.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("revision_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Success.", body = CareerSiteRevision),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn get_career_site_revision() {}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/career-site/revisions/generate", tag = "career-site",
    operation_id = "generateCareerSiteRevision",
    description = "Career site contract preview. Requires a user session with career_site.manage.",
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
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn generate_career_site_revision() {}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/career-site/revisions/{revision_id}/publish", tag = "career-site",
    operation_id = "publishCareerSiteRevision",
    description = "Career site contract preview. Requires a user session with career_site.manage.",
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
#[allow(dead_code)] // OpenAPI declaration only.
fn publish_career_site_revision() {}

#[utoipa::path(
    get, path = "/v1/public/organizations/{organization_slug}/career-sites", tag = "career-site",
    operation_id = "listPublicCareerSites",
    params(("organization_slug" = String, Path)),
    responses(
        (status = 200, description = "Success.", body = PublicCareerSites),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn list_public_career_sites() {}

#[utoipa::path(
    get, path = "/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}", tag = "career-site",
    operation_id = "getPublicCareerSite",
    params(("organization_slug" = String, Path), ("career_site_slug" = String, Path)),
    responses(
        (status = 200, description = "Success.", body = PublicCareerSite),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn get_public_career_site() {}

#[derive(OpenApi)]
#[openapi(
    paths(
        get_career_site_settings,
        update_career_site_settings,
        list_career_site_revisions,
        save_career_site_revision,
        get_career_site_revision,
        generate_career_site_revision,
        publish_career_site_revision,
        list_public_career_sites,
        get_public_career_site,
    ),
    components(schemas(CareerSiteJobFacets)),
    tags((name = "career-site", description = "Career site contract preview.")),
)]
struct CareerSiteContract;

pub(crate) fn add_to(document: &mut utoipa::openapi::OpenApi) {
    let mut preview = CareerSiteContract::openapi();
    let components = preview.components.as_mut().expect("career site components");
    let blocks = components
        .schemas
        .get_mut(CareerSiteBlock::name().as_ref())
        .expect("career site blocks");
    document::close_block_variants(blocks);

    for path in preview.paths.paths.values_mut() {
        for operation in [&mut path.get, &mut path.post, &mut path.patch]
            .into_iter()
            .flatten()
        {
            operation.extensions = Some(
                [("x-contract-only", serde_json::Value::Bool(true))]
                    .into_iter()
                    .collect(),
            );
        }
    }
    document.merge(preview);

    // Response additions remain optional until S1 serves them.
    let components = document.components.as_mut().expect("API components");
    for (target, additions) in [
        ("PublicJobSummaryBody", CareerSiteJobFields::schema()),
        ("PublicJobListBody", CareerSiteJobListFields::schema()),
        ("JobBody", CareerSiteJobFields::schema()),
    ] {
        let RefOr::T(Schema::Object(mut additions)) = additions else {
            unreachable!("career site job additions are object schemas")
        };
        if target == "JobBody" {
            additions.properties.remove("career_site_slug");
        }
        let Some(RefOr::T(Schema::Object(object))) = components.schemas.get_mut(target) else {
            unreachable!("{target} is an object schema")
        };
        object.properties.append(&mut additions.properties);
    }
    let RefOr::T(Schema::Object(department)) = CareerSiteJobDepartment::schema() else {
        unreachable!("career site department is an object schema")
    };
    for (live, preview, path, method) in [
        (
            "CreateJob",
            "CreateJobCareerSitePreview",
            "/v1/business-units/{business_unit_id}/jobs",
            utoipa::openapi::path::HttpMethod::Post,
        ),
        (
            "UpdateJob",
            "UpdateJobCareerSitePreview",
            "/v1/business-units/{business_unit_id}/jobs/{job_id}",
            utoipa::openapi::path::HttpMethod::Patch,
        ),
    ] {
        let Some(RefOr::T(Schema::Object(mut schema))) = components.schemas.get(live).cloned()
        else {
            unreachable!("{live} is an object schema")
        };
        schema.properties.extend(department.properties.clone());
        schema.description =
            Some("Career site contract preview. S1 will accept this job request.".to_owned());
        schema
            .extensions
            .get_or_insert_with(Default::default)
            .insert("x-contract-only".to_owned(), serde_json::Value::Bool(true));
        components.schemas.insert(preview.to_owned(), schema.into());
        let path = document.paths.paths.get_mut(path).expect("job write path");
        let operation = match method {
            utoipa::openapi::path::HttpMethod::Post => &mut path.post,
            utoipa::openapi::path::HttpMethod::Patch => &mut path.patch,
            _ => unreachable!("job writes use POST or PATCH"),
        };
        operation
            .as_mut()
            .expect("job write operation")
            .description
            .get_or_insert_with(String::new)
            .push_str(&format!(
                "\n\nThe live API returns 422 for `department` until S1. See `{preview}` for the future request shape."
            ));
    }

    let operation = document
        .paths
        .paths
        .get_mut("/v1/public/organizations/{organization_slug}/jobs")
        .and_then(|path| path.get.as_mut())
        .expect("public jobs list");
    operation
        .description
        .get_or_insert_with(String::new)
        .push_str("\n\nThe career site filters and facets are a contract preview.");
    operation
        .parameters
        .get_or_insert_with(Vec::new)
        .extend(CareerSiteJobFilters::into_params(|| {
            Some(utoipa::openapi::path::ParameterIn::Query)
        }));
}
