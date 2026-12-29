//! Recruiting analytics (docs/specs/recruiting-analytics-and-spam-clusters.md §6, §7; ADR 0021
//! A1, A2): the dashboards and their drill-down, computed in PostgreSQL at request time.
//!
//! The module writes nothing and has no cache. Every read goes through one
//! [`AnalyticsSnapshot`], takes the snapshot's `as_of` as a bound parameter, and filters on the
//! organization and on the business units the caller resolved (REL-01).

mod dashboards;
mod decimal;
mod drilldown;
mod interviews;
mod offers;
mod period;
#[cfg(feature = "test-support")]
pub mod reference;
mod snapshot;
mod sql;
#[cfg(all(test, feature = "test-support"))]
mod tests;
mod widgets;

pub use dashboards::{DEFAULT_FEEDBACK_SLA_HOURS, Dashboard, DashboardRequest, dashboard};
pub use decimal::{Decimal2, InvalidDecimal};
pub use drilldown::{
    DrilldownItem, DrilldownPage, DrilldownRequest, Measure, check_drilldown, decode_cursor,
    drilldown,
};
pub use period::{InvalidPeriod, Period};
pub use snapshot::AnalyticsSnapshot;
pub use widgets::{BreakdownRow, FunnelBar, MeasureUnit, MetricValue, SeriesPoint, Widget};

use crate::db::DbError;

/// Why analytics answered nothing.
#[derive(Debug, thiserror::Error)]
pub enum AnalyticsError {
    /// The job is not in the included units.
    #[error("not found")]
    NotFound,
    /// The widget, bar, or measure of a drill-down does not exist or has no list behind it.
    #[error("not drillable")]
    NotDrillable,
    #[error(transparent)]
    Database(#[from] DbError),
}

impl From<sqlx::Error> for AnalyticsError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error.into())
    }
}
