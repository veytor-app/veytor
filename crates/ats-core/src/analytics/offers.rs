//! The Offers dashboard (spec §7.7) and the offer acceptance rate (§6.6).

use super::widgets::{breakdown, duration, rate_kpi};
use super::{FunnelBar, MeasureUnit, Widget};

/// The bars of the offer funnel, in order.
pub(super) const OFFER_BARS: [&str; 4] = ["created", "approved", "sent", "accepted"];

pub(super) fn acceptance_rate() -> Widget {
    rate_kpi("offer_acceptance_rate", None, 0, 0)
}

pub(super) fn widgets() -> Vec<Widget> {
    let bars = OFFER_BARS
        .into_iter()
        .map(|key| FunnelBar {
            key: key.to_owned(),
            stage_id: None,
            label: None,
            reached: 0,
            passthrough_rate: None,
        })
        .collect();
    vec![
        acceptance_rate(),
        Widget::Funnel {
            key: "offer_funnel".to_owned(),
            bars,
        },
        breakdown("offer_outcomes", Vec::new(), false),
        breakdown("decline_reasons", Vec::new(), false),
        duration("approval_time", MeasureUnit::Hours, 0, None, None),
        duration("time_to_answer", MeasureUnit::Days, 0, None, None),
    ]
}
