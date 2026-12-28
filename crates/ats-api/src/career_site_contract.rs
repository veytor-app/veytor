//! Career site wire types.

use ats_core::business_units::IndustryVertical;
use ats_core::career_site::document::{
    CareerSiteArchetype, CareerSiteBlock, CareerSiteCornerRadius, CareerSiteDensity,
    CareerSiteDocument, CareerSiteFontPair, CareerSiteHeroVariant, CareerSiteSurfaceStyle,
    CareerSiteThemeMode,
};
use ats_core::career_site::inspirations::CareerSiteInspiration;
use ats_core::career_site::theme::{CareerSitePalette, CareerSiteSurfaces};
use ats_core::ids::CareerSiteRevisionId;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::error::ProblemDetails;
use crate::routes::jobs::JobLanguageName;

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
    /// A preset of the inspiration catalogue, whose style the site takes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub inspiration_preset_id: Option<String>,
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
    pub archetype: CareerSiteArchetype,
    pub surface_style: CareerSiteSurfaceStyle,
    pub corner_radius: CareerSiteCornerRadius,
    pub density: CareerSiteDensity,
    pub hero_variant: CareerSiteHeroVariant,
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

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct CareerSiteJobFacets {
    pub countries: Vec<String>,
    pub departments: Vec<String>,
}

/// The presets of one vertical.
#[derive(Serialize, ToSchema)]
pub struct CareerSiteInspirationList {
    pub items: Vec<CareerSiteInspirationItem>,
}

/// One preset with the colors of its default theme.
#[derive(Serialize, ToSchema)]
pub struct CareerSiteInspirationItem {
    #[serde(flatten)]
    pub preset: CareerSiteInspiration,
    pub palette: CareerSitePalette,
}

#[derive(Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub struct ListCareerSiteInspirations {
    pub vertical: IndustryVertical,
    /// Of the names and placeholder texts. Default `en-US`.
    #[serde(default)]
    pub language: Option<JobLanguageName>,
}
