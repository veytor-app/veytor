//! The widgets a dashboard answers (spec §7.2).

use std::collections::BTreeMap;

use serde::Serialize;
use utoipa::ToSchema;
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
#[serde(untagged)]
pub enum MetricValue {
    Count(i64),
    Decimal(Option<Decimal2>),
    Text(String),
}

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
