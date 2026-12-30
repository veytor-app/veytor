//! The widgets a dashboard answers (spec §7.2).

use std::collections::BTreeMap;

use serde::Serialize;
use utoipa::openapi::RefOr;
use utoipa::openapi::schema::{
    AnyOfBuilder, KnownFormat, ObjectBuilder, Schema, SchemaFormat, SchemaType, Type,
};
use utoipa::{PartialSchema, ToSchema};
use uuid::Uuid;

use super::Decimal2;

/// What the numbers of a widget count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MeasureUnit {
    Count,
    Percent,
    Days,
    Hours,
}

/// One value: a count is an integer; a rate or a duration is a string with two decimals, or
/// `null` when its denominator is zero; `text` is a key such as a job's status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum MetricValue {
    Count(i64),
    Decimal(Option<Decimal2>),
    Text(String),
}

/// The variants overlap, a decimal being a string too, so the schema is `anyOf`: the derived
/// `oneOf` would refuse every rate.
impl PartialSchema for MetricValue {
    fn schema() -> RefOr<Schema> {
        let of = |kind| ObjectBuilder::new().schema_type(SchemaType::new(kind));
        AnyOfBuilder::new()
            .item(of(Type::Integer).format(Some(SchemaFormat::KnownFormat(KnownFormat::Int64))))
            .item(Decimal2::schema())
            .item(of(Type::Null))
            .item(of(Type::String))
            .description(Some(
                "One value: a count is an integer; a rate or a duration is a string with two \
                 decimals, or `null` when its denominator is zero; `text` is a key such as a \
                 job's status.",
            ))
            .into()
    }
}

impl ToSchema for MetricValue {}

/// One bar of a funnel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct FunnelBar {
    /// The default stage key, or the stage's ID for a custom stage of a job funnel.
    pub key: String,
    /// Present in a job funnel.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub stage_id: Option<Uuid>,
    /// The stage's custom name, in a job funnel.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub reached: i64,
    pub passthrough_rate: Option<Decimal2>,
}

/// One row of a breakdown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct BreakdownRow {
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub values: BTreeMap<String, MetricValue>,
}

/// One week of a series.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SeriesPoint {
    /// The Monday of the ISO week.
    pub week_start: String,
    /// The period holds only a part of the week.
    pub partial: bool,
    pub value: i64,
}

/// One widget of a dashboard, identified by a stable `key` the frontend translates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Widget {
    Kpi {
        key: String,
        value: MetricValue,
        unit: MeasureUnit,
        #[serde(skip_serializing_if = "Option::is_none")]
        numerator: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        denominator: Option<i64>,
    },
    Duration {
        key: String,
        unit: MeasureUnit,
        median: Option<Decimal2>,
        mean: Option<Decimal2>,
        count: i64,
    },
    Funnel {
        key: String,
        bars: Vec<FunnelBar>,
    },
    Breakdown {
        key: String,
        rows: Vec<BreakdownRow>,
        drillable: bool,
    },
    Series {
        key: String,
        unit: MeasureUnit,
        points: Vec<SeriesPoint>,
    },
}

pub(super) fn count_kpi(key: &str, value: i64) -> Widget {
    Widget::Kpi {
        key: key.to_owned(),
        value: MetricValue::Count(value),
        unit: MeasureUnit::Count,
        numerator: None,
        denominator: None,
    }
}

/// A share in percent, with the two counts it is made of.
pub(super) fn rate_kpi(
    key: &str,
    value: Option<Decimal2>,
    numerator: i64,
    denominator: i64,
) -> Widget {
    Widget::Kpi {
        key: key.to_owned(),
        value: MetricValue::Decimal(value),
        unit: MeasureUnit::Percent,
        numerator: Some(numerator),
        denominator: Some(denominator),
    }
}

pub(super) fn duration(
    key: &str,
    unit: MeasureUnit,
    count: i64,
    median: Option<Decimal2>,
    mean: Option<Decimal2>,
) -> Widget {
    Widget::Duration {
        key: key.to_owned(),
        unit,
        median,
        mean,
        count,
    }
}

pub(super) fn breakdown(key: &str, rows: Vec<BreakdownRow>, drillable: bool) -> Widget {
    Widget::Breakdown {
        key: key.to_owned(),
        rows,
        drillable,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_value_schema_accepts_every_kind_of_value() {
        let schema = serde_json::to_value(MetricValue::schema()).expect("a schema");
        let validator = jsonschema::validator_for(&schema).expect("a valid schema");
        for value in [
            MetricValue::Count(3),
            MetricValue::Decimal(Decimal2::from_ratio(300, 7)),
            MetricValue::Decimal(None),
            MetricValue::Text("open".to_owned()),
        ] {
            let value = serde_json::to_value(value).expect("a value");
            assert!(validator.is_valid(&value), "{value}");
        }
        for value in [json!(true), json!({}), json!([])] {
            assert!(!validator.is_valid(&value), "{value}");
        }
    }
}
