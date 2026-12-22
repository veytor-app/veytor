//! Version 1 block document shared by storage, the builder and public pages.

use serde::{Deserialize, Deserializer, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CareerSiteDocument {
    #[schema(minimum = 1, maximum = 1)]
    pub version: u8,
    pub theme: CareerSiteTheme,
    #[schema(min_items = 2, max_items = 8)]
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
