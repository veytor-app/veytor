//! The Interviews & SLA dashboard (spec §7.6). Scorecards are read only through the counts and
//! statuses repository (`scorecards::statuses`), never their content.

use uuid::Uuid;

use super::dashboards::{Scope, decimal, duration, values};
use super::sql::duration_in;
use super::widgets::{self, breakdown, count_kpi, rate_kpi};
use super::{
    AnalyticsError, AnalyticsSnapshot, BreakdownRow, Decimal2, MeasureUnit, MetricValue, Widget,
};
use crate::scorecards;

/// The bookings made in the period, and the interviews that took place in it.
pub(super) const EVENTS: &str = "
SELECT count(*) FILTER (WHERE booked_at >= to_timestamp($3::float8 / 1000000)
           AND booked_at < to_timestamp($4::float8 / 1000000)
           AND booked_at <= to_timestamp($5::float8 / 1000000)),
       count(*) FILTER (WHERE status = 'confirmed' AND ends_at >= to_timestamp($3::float8 / 1000000)
           AND ends_at < to_timestamp($4::float8 / 1000000)
           AND ends_at <= to_timestamp($5::float8 / 1000000))
FROM scheduled_events
WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2)";

pub(super) const CANCELLED: &str = r#"
SELECT cancel_reason COLLATE "C", count(*)
FROM scheduled_events
WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2) AND status = 'cancelled'
  AND cancelled_at >= to_timestamp($3::float8 / 1000000)
  AND cancelled_at < to_timestamp($4::float8 / 1000000)
  AND cancelled_at <= to_timestamp($5::float8 / 1000000)
GROUP BY 1
ORDER BY 1"#;

/// From a link's creation to its first booking, for the links first booked in the period.
pub(super) const LINK_TO_BOOKING: &str = concat!(
    "WITH booked AS (
    SELECT link_id, min(booked_at) AS first FROM scheduled_events
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2)
    GROUP BY link_id
    HAVING min(booked_at) >= to_timestamp($3::float8 / 1000000)
       AND min(booked_at) < to_timestamp($4::float8 / 1000000)
       AND min(booked_at) <= to_timestamp($5::float8 / 1000000)
), times AS (
    SELECT floor(extract(epoch FROM b.first) - extract(epoch FROM l.created_at)) AS seconds
    FROM booked b
    JOIN scheduling_links l ON l.id = b.link_id
    WHERE /*tenant*/l.organization_id = $1 AND l.business_unit_id = ANY($2)
) ",
    duration_in!("3600", "times")
);

/// The links whose expiry is in the period, and those of them that expired.
pub(super) const LINKS_EXPIRED: &str = "
SELECT expired, expiring, veytor_round2(expired * 100, expiring)
FROM (
    SELECT count(*) FILTER (WHERE status = 'expired') AS expired, count(*) AS expiring
    FROM scheduling_links
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2)
      AND expires_at >= to_timestamp($3::float8 / 1000000)
      AND expires_at < to_timestamp($4::float8 / 1000000)
) AS counted";

/// The most jobs `feedback_by_job` lists.
const MAX_JOBS: usize = 500;

pub(super) async fn widgets(
    snapshot: &mut AnalyticsSnapshot,
    scope: &Scope,
    sla_hours: u16,
) -> Result<Vec<Widget>, AnalyticsError> {
    let (booked, held): (i64, i64) = scope
        .bind(sqlx::query_as(EVENTS))
        .fetch_one(snapshot.statement("interviews_booked"))
        .await?;
    let cancelled: Vec<(String, i64)> = scope
        .bind(sqlx::query_as(CANCELLED))
        .fetch_all(snapshot.statement("interviews_cancelled"))
        .await?;
    let cancelled = cancelled
        .into_iter()
        .map(|(reason, interviews)| BreakdownRow {
            key: reason,
            label: None,
            values: values([("interviews", MetricValue::Count(interviews))]),
        })
        .collect();
    let link_to_booking = duration(
        snapshot,
        scope,
        "link_to_booking",
        MeasureUnit::Hours,
        LINK_TO_BOOKING,
    )
    .await?;
    let (expired, expiring, expired_rate): (i64, i64, Option<String>) = scope
        .bind(sqlx::query_as(LINKS_EXPIRED))
        .fetch_one(snapshot.statement("links_expired_rate"))
        .await?;

    let feedback = scope.feedback();
    let latency =
        scorecards::feedback_latency(snapshot.statement("feedback_latency"), &feedback).await?;
    let rows =
        scorecards::feedback_by_job(snapshot.statement("feedback_by_job"), &feedback, sla_hours)
            .await?;
    let mut totals = (0, 0, 0, None::<Decimal2>, 0);
    let mut jobs = Vec::with_capacity(rows.len());
    for row in rows {
        let rate = decimal(row.within_sla_rate)?;
        match row.job_id {
            None => {
                totals = (
                    row.requested,
                    row.submitted,
                    row.within_sla,
                    rate,
                    row.overdue,
                );
            }
            Some(job) if jobs.len() < MAX_JOBS => jobs.push(job_row(
                job,
                row.title,
                row.requested,
                row.submitted,
                rate,
                row.overdue,
            )),
            Some(_) => {}
        }
    }
    let (requested, submitted, within, within_rate, overdue) = totals;

    Ok(vec![
        count_kpi("interviews_booked", booked),
        count_kpi("interviews_held", held),
        breakdown("interviews_cancelled", cancelled, false),
        link_to_booking,
        rate_kpi(
            "links_expired_rate",
            decimal(expired_rate)?,
            expired,
            expiring,
        ),
        count_kpi("feedback_requested", requested),
        widgets::duration(
            "feedback_latency",
            MeasureUnit::Hours,
            latency.n,
            decimal(latency.median)?,
            decimal(latency.mean)?,
        ),
        rate_kpi("feedback_within_sla_rate", within_rate, within, submitted),
        count_kpi("feedback_overdue", overdue),
        breakdown("feedback_by_job", jobs, false),
    ])
}

/// A row of `feedback_by_job`. No row names an interviewer (spec §3).
fn job_row(
    job: Uuid,
    title: Option<String>,
    requested: i64,
    submitted: i64,
    within_sla_rate: Option<Decimal2>,
    overdue: i64,
) -> BreakdownRow {
    BreakdownRow {
        key: job.to_string(),
        label: title,
        values: values([
            ("requested", MetricValue::Count(requested)),
            ("submitted", MetricValue::Count(submitted)),
            ("within_sla_rate", MetricValue::Decimal(within_sla_rate)),
            ("overdue", MetricValue::Count(overdue)),
        ]),
    }
}
