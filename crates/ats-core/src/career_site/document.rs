//! The block document shared by storage, the builder and public pages.

use serde::{Deserialize, Deserializer, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CareerSiteDocument {
    /// Version 1 documents are read unchanged; every new revision is stored as version 2.
    #[schema(minimum = 1, maximum = 2)]
    pub version: u8,
    pub theme: CareerSiteTheme,
    #[schema(min_items = 2, max_items = 12)]
    pub blocks: Vec<CareerSiteBlock>,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CareerSiteTheme {
    pub theme_mode: CareerSiteThemeMode,
    #[schema(pattern = "^#[0-9A-Fa-f]{6}$")]
    pub brand_primary_color: String,
    pub font_pair: CareerSiteFontPair,
    #[schema(
        required = true,
        max_length = 2048,
        format = "uri",
        pattern = "^https://"
    )]
    #[serde(deserialize_with = "Option::deserialize")]
    pub logo_url: Option<String>,
    // The members below are absent from version 1 documents: their defaults are today's look.
    #[serde(default)]
    #[schema(required = true)]
    pub archetype: CareerSiteArchetype,
    #[serde(default)]
    #[schema(required = true)]
    pub surface_style: CareerSiteSurfaceStyle,
    #[serde(default)]
    #[schema(required = true)]
    pub corner_radius: CareerSiteCornerRadius,
    #[serde(default)]
    #[schema(required = true)]
    pub density: CareerSiteDensity,
    #[serde(default)]
    #[schema(required = true)]
    pub hero_variant: CareerSiteHeroVariant,
}

/// The version of every document the server stores.
pub const DOCUMENT_VERSION: u8 = 2;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CareerSiteArchetype {
    #[default]
    EditorialMinimal,
    AiNative,
    ConsumerImmersive,
    B2bTransparent,
    FintechModern,
    LifestyleRetail,
    CreativeStudio,
    MobilityFrontline,
    MarketplaceScale,
    ModernEnterprise,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CareerSiteSurfaceStyle {
    Flat,
    Elevated,
    Glass,
    #[default]
    Bordered,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CareerSiteCornerRadius {
    Sharp,
    #[default]
    Medium,
    Rounded,
    Pill,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CareerSiteDensity {
    Airy,
    #[default]
    Balanced,
    Compact,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CareerSiteHeroVariant {
    #[default]
    EditorialCentered,
    SplitAsymmetric,
    BoldBanner,
    Manifesto,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CareerSiteThemeMode {
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CareerSiteFontPair {
    Veytor,
    SystemSans,
    SystemSerif,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CareerSiteIcon {
    Award,
    BookOpen,
    Briefcase,
    Calendar,
    Clock,
    Coffee,
    Compass,
    Globe,
    GraduationCap,
    Handshake,
    Heart,
    HeartPulse,
    House,
    Laptop,
    Leaf,
    Lightbulb,
    MapPin,
    Rocket,
    Shield,
    Sparkles,
    Star,
    Target,
    Users,
    Wallet,
}

fn block_id<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Uuid>, D::Error> {
    Uuid::deserialize(deserializer).map(Some)
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum CareerSiteBlock {
    Hero {
        #[serde(
            default,
            deserialize_with = "block_id",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
        id: Option<Uuid>,
        #[schema(min_length = 1, max_length = 120)]
        headline: String,
        #[schema(max_length = 300)]
        subheadline: String,
        #[schema(min_length = 1, max_length = 40)]
        cta_label: String,
    },
    StatsStrip {
        #[serde(
            default,
            deserialize_with = "block_id",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
        id: Option<Uuid>,
        #[schema(min_items = 2, max_items = 4)]
        items: Vec<CareerSiteStat>,
    },
    CultureValues {
        #[serde(
            default,
            deserialize_with = "block_id",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
        id: Option<Uuid>,
        #[schema(min_length = 1, max_length = 80)]
        title: String,
        #[schema(min_items = 2, max_items = 6)]
        items: Vec<CareerSiteFeature>,
    },
    BenefitsGrid {
        #[serde(
            default,
            deserialize_with = "block_id",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
        id: Option<Uuid>,
        #[schema(min_length = 1, max_length = 80)]
        title: String,
        #[schema(min_items = 2, max_items = 12)]
        items: Vec<CareerSiteFeature>,
    },
    TeamTestimonials {
        #[serde(
            default,
            deserialize_with = "block_id",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
        id: Option<Uuid>,
        #[schema(min_length = 1, max_length = 80)]
        title: String,
        #[schema(min_items = 1, max_items = 6)]
        items: Vec<CareerSiteTestimonial>,
    },
    OpenRolesBoard {
        #[serde(
            default,
            deserialize_with = "block_id",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
        id: Option<Uuid>,
        #[schema(min_length = 1, max_length = 80)]
        title: String,
        filters: CareerSiteRoleFilters,
    },
    FaqAccordion {
        #[serde(
            default,
            deserialize_with = "block_id",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
        id: Option<Uuid>,
        #[schema(min_length = 1, max_length = 80)]
        title: String,
        #[schema(min_items = 1, max_items = 12)]
        items: Vec<CareerSiteQuestion>,
    },
    CtaBanner {
        #[serde(
            default,
            deserialize_with = "block_id",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
        id: Option<Uuid>,
        #[schema(min_length = 1, max_length = 120)]
        headline: String,
        #[schema(min_length = 1, max_length = 40)]
        button_label: String,
    },
    HiringProcess {
        #[serde(
            default,
            deserialize_with = "block_id",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
        id: Option<Uuid>,
        #[schema(min_length = 1, max_length = 80)]
        title: String,
        #[schema(max_length = 300)]
        subtitle: String,
        #[schema(min_items = 2, max_items = 6)]
        steps: Vec<CareerSiteHiringStep>,
    },
    ProblemSpaces {
        #[serde(
            default,
            deserialize_with = "block_id",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
        id: Option<Uuid>,
        #[schema(min_length = 1, max_length = 80)]
        title: String,
        #[schema(min_items = 2, max_items = 6)]
        items: Vec<CareerSiteFeature>,
    },
    TalentPoolCta {
        #[serde(
            default,
            deserialize_with = "block_id",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
        id: Option<Uuid>,
        #[schema(min_length = 1, max_length = 120)]
        headline: String,
        #[schema(min_length = 1, max_length = 300)]
        description: String,
        #[schema(min_length = 1, max_length = 40)]
        button_label: String,
    },
    WorkModelHighlight {
        #[serde(
            default,
            deserialize_with = "block_id",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
        id: Option<Uuid>,
        #[schema(min_length = 1, max_length = 80)]
        title: String,
        #[schema(min_length = 1, max_length = 300)]
        model_summary: String,
        #[schema(min_items = 2, max_items = 4)]
        highlights: Vec<CareerSiteFeature>,
    },
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CareerSiteHiringStep {
    /// The step's position, from 1.
    #[schema(minimum = 1, maximum = 6)]
    pub step_number: u8,
    #[schema(min_length = 1, max_length = 60)]
    pub title: String,
    #[schema(min_length = 1, max_length = 300)]
    pub description: String,
    /// Such as "30 minutes"; may be empty.
    #[schema(max_length = 40)]
    pub duration_hint: String,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CareerSiteStat {
    #[schema(min_length = 1, max_length = 16)]
    pub value: String,
    #[schema(min_length = 1, max_length = 60)]
    pub label: String,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CareerSiteFeature {
    #[schema(min_length = 1, max_length = 60)]
    pub title: String,
    #[schema(min_length = 1, max_length = 300)]
    pub description: String,
    pub icon: CareerSiteIcon,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CareerSiteTestimonial {
    #[schema(min_length = 1, max_length = 500)]
    pub quote: String,
    #[schema(min_length = 1, max_length = 80)]
    pub author_name: String,
    #[schema(max_length = 80)]
    pub author_role: String,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CareerSiteRoleFilters {
    pub country: bool,
    pub department: bool,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CareerSiteQuestion {
    #[schema(min_length = 1, max_length = 200)]
    pub question: String,
    #[schema(min_length = 1, max_length = 1000)]
    pub answer: String,
}

/// Mirror Serde's closed objects in the OpenAPI representation of the tagged variants.
pub fn close_block_variants(schema: &mut utoipa::openapi::RefOr<utoipa::openapi::schema::Schema>) {
    use utoipa::openapi::{
        RefOr,
        schema::{AdditionalProperties, Schema},
    };

    let RefOr::T(Schema::OneOf(variants)) = schema else {
        unreachable!("career site block schema is a tagged union");
    };
    for variant in &mut variants.items {
        let RefOr::T(Schema::Object(object)) = variant else {
            unreachable!("each tagged block is an object");
        };
        object.additional_properties = Some(Box::new(AdditionalProperties::FreeForm(false)));
    }
}

/// The same structural contract as the block document, with the logo supplied by the server.
pub fn generation_schema() -> Result<crate::ai::JsonSchema, crate::ai::schema::InvalidSchema> {
    use std::collections::BTreeMap;

    use serde_json::Value;
    use utoipa::PartialSchema;

    let mut refs = Vec::new();
    CareerSiteDocument::schemas(&mut refs);
    let mut components: BTreeMap<_, _> = refs.into_iter().collect();
    close_block_variants(
        components
            .get_mut(CareerSiteBlock::name().as_ref())
            .expect("block schema"),
    );
    let mut components: BTreeMap<_, Value> = components
        .into_iter()
        .map(|(name, schema)| {
            (
                name,
                serde_json::to_value(schema).expect("serializable component"),
            )
        })
        .collect();
    let theme = components
        .get_mut(CareerSiteTheme::name().as_ref())
        .expect("theme schema");
    theme["properties"]
        .as_object_mut()
        .expect("theme properties")
        .remove("logo_url");
    theme["required"]
        .as_array_mut()
        .expect("required theme properties")
        .retain(|item| item != "logo_url");
    // No talent pool intake exists yet, so the model is not offered the block.
    components
        .get_mut(CareerSiteBlock::name().as_ref())
        .expect("block schema")["oneOf"]
        .as_array_mut()
        .expect("block variants")
        .retain(|variant| variant["properties"]["type"]["enum"][0] != "talent_pool_cta");
    let mut schema =
        serde_json::to_value(CareerSiteDocument::schema()).expect("serializable document schema");
    inline_components(&mut schema, &components);
    crate::ai::JsonSchema::new(schema)
}

fn inline_components(
    schema: &mut serde_json::Value,
    components: &std::collections::BTreeMap<String, serde_json::Value>,
) {
    use serde_json::Value;

    if let Some(name) = schema["$ref"]
        .as_str()
        .and_then(|value| value.strip_prefix("#/components/schemas/"))
    {
        *schema = components[name].clone();
    }
    match schema {
        Value::Object(properties) => {
            for item in properties.values_mut() {
                inline_components(item, components);
            }
        }
        Value::Array(items) => {
            for item in items {
                inline_components(item, components);
            }
        }
        _ => {}
    }
}
