//! The Interviews & SLA dashboard (spec §7.6).

use super::widgets::{breakdown, count_kpi, duration, rate_kpi};
use super::{MeasureUnit, Widget};

pub(super) fn widgets() -> Vec<Widget> {
    vec![
        count_kpi("interviews_booked", 0),
        count_kpi("interviews_held", 0),
        breakdown("interviews_cancelled", Vec::new(), false),
        duration("link_to_booking", MeasureUnit::Hours, 0, None, None),
        rate_kpi("links_expired_rate", None, 0, 0),
        count_kpi("feedback_requested", 0),
        duration("feedback_latency", MeasureUnit::Hours, 0, None, None),
        rate_kpi("feedback_within_sla_rate", None, 0, 0),
        count_kpi("feedback_overdue", 0),
        breakdown("feedback_by_job", Vec::new(), false),
    ]
}
