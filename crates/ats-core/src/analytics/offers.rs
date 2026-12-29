//! The Offers dashboard (spec §7.7), the offer acceptance rate (§6.6), and the list behind a
//! bar of the offer funnel (§7.9).
//!
//! Expiry is derived at `as_of`: a sent offer whose `expires_at` has passed counts as expired,
//! whatever a resend does later.

use super::dashboards::{Scope, decimal, duration, values};
use super::sql::duration_in;
use super::widgets::{breakdown, rate_kpi};
use super::{
    AnalyticsError, AnalyticsSnapshot, BreakdownRow, FunnelBar, MeasureUnit, MetricValue, Widget,
};

/// The bars of the offer funnel, in order.
pub(super) const OFFER_BARS: [&str; 4] = ["created", "approved", "sent", "accepted"];

/// The column of the cohort that holds the time of a bar of [`OFFER_BARS`].
pub(super) const OFFER_COLUMNS: [&str; 4] = ["created_at", "approved_at", "sent_at", "accepted_at"];

/// The offers created in the period with the time of each step they reached, as the `cohort`
/// entry of a `WITH` list.
///
/// An offer that returns to draft, or is withdrawn before the send, loses `approved_at`, but it
/// was approved: a revision all of whose approvals say so is the record (spec §7.7, "ever had").
macro_rules! offer_cohort {
    () => {
        r"WITH cohort AS MATERIALIZED (
    SELECT o.id, o.business_unit_id, o.job_id, o.application_id, o.created_at,
           coalesce(o.approved_at, (
               SELECT max(a.decided_at) FROM offer_approvals a
               WHERE a.organization_id = $1 AND a.business_unit_id = o.business_unit_id
                 AND a.offer_id = o.id
               GROUP BY a.revision
               HAVING bool_and(a.decision IS NOT DISTINCT FROM 'approved')
               ORDER BY a.revision DESC
               LIMIT 1)) AS approved_at,
           o.sent_at, CASE WHEN o.status = 'accepted' THEN o.answered_at END AS accepted_at
    FROM job_offers o
    WHERE /*tenant*/o.organization_id = $1 AND o.business_unit_id = ANY($2)
      AND o.created_at >= to_timestamp($3::float8 / 1000000)
      AND o.created_at < to_timestamp($4::float8 / 1000000)
      AND o.created_at <= to_timestamp($5::float8 / 1000000)
)"
    };
}
pub(super) use offer_cohort;

pub(super) const FUNNEL: &str = concat!(
    offer_cohort!(),
    "
SELECT r1, r2, r3, r4, veytor_round2(r2 * 100, r1), veytor_round2(r3 * 100, r2),
       veytor_round2(r4 * 100, r3)
FROM (SELECT count(*) AS r1, count(approved_at) AS r2, count(sent_at) AS r3,
             count(accepted_at) AS r4
      FROM cohort) AS counted"
);

/// The offers whose outcome is in the period. Each branch is a range of
/// `job_offers_analytics_idx`: the answered ones by `answered_at`, the others by status.
pub(super) const OUTCOMES: &str = "
SELECT accepted, declined, expired, withdrawn,
       veytor_round2(accepted * 100, accepted + declined + expired)
FROM (
    SELECT count(*) FILTER (WHERE status = 'accepted') AS accepted,
           count(*) FILTER (WHERE status = 'declined') AS declined,
           count(*) FILTER (WHERE status = 'sent_to_candidate') AS expired,
           count(*) FILTER (WHERE status = 'withdrawn') AS withdrawn
    FROM (
    SELECT status FROM job_offers
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2) AND status IN ('accepted', 'declined')
      AND answered_at >= to_timestamp($3::float8 / 1000000)
      AND answered_at < to_timestamp($4::float8 / 1000000)
      AND answered_at <= to_timestamp($5::float8 / 1000000)
    UNION ALL
    SELECT status FROM job_offers
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2) AND status = 'sent_to_candidate'
      AND expires_at >= to_timestamp($3::float8 / 1000000)
      AND expires_at < to_timestamp($4::float8 / 1000000)
      AND expires_at <= to_timestamp($5::float8 / 1000000)
    UNION ALL
    SELECT status FROM job_offers
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2) AND status = 'withdrawn'
      AND withdrawn_at >= to_timestamp($3::float8 / 1000000)
      AND withdrawn_at < to_timestamp($4::float8 / 1000000)
      AND withdrawn_at <= to_timestamp($5::float8 / 1000000)
    ) AS ended
) AS counted";

/// Erasure clears the reason of a declined offer, which then counts as `unspecified`.
pub(super) const DECLINE_REASONS: &str = r#"
SELECT coalesce(decline_reason, 'unspecified') COLLATE "C", count(*)
FROM job_offers
WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2) AND status = 'declined'
  AND answered_at >= to_timestamp($3::float8 / 1000000)
  AND answered_at < to_timestamp($4::float8 / 1000000)
  AND answered_at <= to_timestamp($5::float8 / 1000000)
GROUP BY 1
ORDER BY 1"#;

/// `submitted_at` is that of the approved revision while `approved_at` is set.
pub(super) const APPROVAL_TIME: &str = concat!(
    "WITH times AS (
    SELECT floor(extract(epoch FROM approved_at) - extract(epoch FROM submitted_at)) AS seconds
    FROM job_offers
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2)
      AND approved_at >= to_timestamp($3::float8 / 1000000)
      AND approved_at < to_timestamp($4::float8 / 1000000)
      AND approved_at <= to_timestamp($5::float8 / 1000000)
      AND submitted_at IS NOT NULL
) ",
    duration_in!("3600", "times")
);

pub(super) const TIME_TO_ANSWER: &str = concat!(
    "WITH times AS (
    SELECT floor(extract(epoch FROM answered_at) - extract(epoch FROM sent_at)) AS seconds
    FROM job_offers
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2)
      AND status IN ('accepted', 'declined')
      AND answered_at >= to_timestamp($3::float8 / 1000000)
      AND answered_at < to_timestamp($4::float8 / 1000000)
      AND answered_at <= to_timestamp($5::float8 / 1000000)
) ",
    duration_in!("86400", "times")
);

/// The offers that ended in the period, and the acceptance rate among the candidates' answers
/// and the expiries.
pub(super) struct Outcomes {
    pub(super) rate: Widget,
    by_outcome: Widget,
}

pub(super) async fn outcomes(
    snapshot: &mut AnalyticsSnapshot,
    scope: &Scope,
    key: &'static str,
) -> Result<Outcomes, sqlx::Error> {
    let (accepted, declined, expired, withdrawn, rate): (i64, i64, i64, i64, Option<String>) =
        scope
            .bind(sqlx::query_as(OUTCOMES))
            .fetch_one(snapshot.statement(key))
            .await?;
    let rows = [
        ("accepted", accepted),
        ("declined", declined),
        ("expired", expired),
        ("withdrawn", withdrawn),
    ]
    .into_iter()
    .map(|(outcome, offers)| offers_row(outcome.to_owned(), offers))
    .collect();
    Ok(Outcomes {
        rate: rate_kpi(
            "offer_acceptance_rate",
            decimal(rate)?,
            accepted,
            accepted + declined + expired,
        ),
        by_outcome: breakdown("offer_outcomes", rows, false),
    })
}

fn offers_row(key: String, offers: i64) -> BreakdownRow {
    BreakdownRow {
        key,
        label: None,
        values: values([("offers", MetricValue::Count(offers))]),
    }
}

type FunnelRow = (
    i64,
    i64,
    i64,
    i64,
    Option<String>,
    Option<String>,
    Option<String>,
);

pub(super) async fn widgets(
    snapshot: &mut AnalyticsSnapshot,
    scope: &Scope,
) -> Result<Vec<Widget>, AnalyticsError> {
    let outcomes = outcomes(snapshot, scope, "offer_outcomes").await?;
    let (created, approved, sent, accepted, to_approved, to_sent, to_accepted): FunnelRow = scope
        .bind(sqlx::query_as(FUNNEL))
        .fetch_one(snapshot.statement("offer_funnel"))
        .await?;
    let mut bars = Vec::with_capacity(OFFER_BARS.len());
    for ((key, reached), rate) in OFFER_BARS
        .into_iter()
        .zip([created, approved, sent, accepted])
        .zip([to_approved, to_sent, to_accepted, None])
    {
        bars.push(FunnelBar {
            key: key.to_owned(),
            stage_id: None,
            label: None,
            reached,
            passthrough_rate: decimal(rate)?,
        });
    }
    let reasons: Vec<(String, i64)> = scope
        .bind(sqlx::query_as(DECLINE_REASONS))
        .fetch_all(snapshot.statement("decline_reasons"))
        .await?;
    let reasons = reasons
        .into_iter()
        .map(|(reason, offers)| offers_row(reason, offers))
        .collect();
    let approval_time = duration(
        snapshot,
        scope,
        "approval_time",
        MeasureUnit::Hours,
        APPROVAL_TIME,
    )
    .await?;
    let time_to_answer = duration(
        snapshot,
        scope,
        "time_to_answer",
        MeasureUnit::Days,
        TIME_TO_ANSWER,
    )
    .await?;
    Ok(vec![
        outcomes.rate,
        Widget::Funnel {
            key: "offer_funnel".to_owned(),
            bars,
        },
        outcomes.by_outcome,
        breakdown("decline_reasons", reasons, false),
        approval_time,
        time_to_answer,
    ])
}
