//! The dashboards of spec §7.3 to §7.8, one statement per widget. Interviews & SLA and Offers have
//! their own modules.

use std::collections::BTreeMap;

use jiff::{Timestamp, ToSpan};
use sqlx::postgres::PgArguments;
use sqlx::query::QueryAs;
use sqlx::{Postgres, Row};
use uuid::Uuid;

use super::period::midnight;
use super::sql::{cohort, created_and_reached, duration_in, fills, hires, moves, reached, stages};
use super::widgets::{self, count_kpi};
use super::{
    AnalyticsError, AnalyticsSnapshot, BreakdownRow, Decimal2, FunnelBar, MeasureUnit, MetricValue,
    Period, SeriesPoint, Widget,
};
use super::{interviews, offers};
use crate::ids::{BusinessUnitId, JobId};
use crate::scorecards::FeedbackScope;

/// The keys of the organization funnel, in order (spec §6.5).
pub(super) const ORGANIZATION_BARS: [&str; 5] =
    ["applied", "screening", "interview", "offer", "hired"];

/// The `feedback_sla_hours` of a request that names none (spec §7.6).
pub const DEFAULT_FEEDBACK_SLA_HOURS: u16 = 48;

/// A dashboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dashboard {
    Executive,
    JobsFunnel,
    Sourcing,
    TalentPrivacy,
    Interviews,
    Offers,
}

impl Dashboard {
    pub const ALL: [Self; 6] = [
        Self::Executive,
        Self::JobsFunnel,
        Self::Sourcing,
        Self::TalentPrivacy,
        Self::Interviews,
        Self::Offers,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Executive => "executive",
            Self::JobsFunnel => "jobs_funnel",
            Self::Sourcing => "sourcing",
            Self::TalentPrivacy => "talent_privacy",
            Self::Interviews => "interviews",
            Self::Offers => "offers",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|d| d.as_str() == value)
    }
}

/// What a dashboard request covers. The caller resolved `units` from its permissions.
#[derive(Debug, Clone)]
pub struct DashboardRequest {
    pub dashboard: Dashboard,
    pub units: Vec<BusinessUnitId>,
    pub period: Period,
    /// `jobs_funnel` only: the job whose funnel is shown.
    pub job: Option<JobId>,
    /// `interviews` only: the hours within which feedback is on time, 1 to 336.
    pub feedback_sla_hours: u16,
}

/// The parameters every statement binds.
pub(super) struct Scope {
    organization: Uuid,
    units: Vec<Uuid>,
    /// The instants in microseconds since the epoch, as the statements take them.
    from: i64,
    end: i64,
    as_of: i64,
}

pub(super) type Query<'q, T> = QueryAs<'q, Postgres, T, PgArguments>;

impl Scope {
    pub(super) fn new(
        snapshot: &AnalyticsSnapshot,
        units: &[BusinessUnitId],
        period: Period,
    ) -> Self {
        Self {
            organization: snapshot.organization_id().as_uuid(),
            units: units.iter().map(|unit| unit.as_uuid()).collect(),
            from: period.from_instant().as_microsecond(),
            end: period.end().as_microsecond(),
            as_of: snapshot.as_of().as_microsecond(),
        }
    }

    pub(super) fn organization(&self) -> Uuid {
        self.organization
    }

    pub(super) fn units(&self) -> Vec<Uuid> {
        self.units.clone()
    }

    /// Binds `$1` to `$5` to a query read column by column.
    fn bind_row<'q>(
        &self,
        query: sqlx::query::Query<'q, Postgres, PgArguments>,
    ) -> sqlx::query::Query<'q, Postgres, PgArguments> {
        query
            .bind(self.organization)
            .bind(self.units.clone())
            .bind(self.from)
            .bind(self.end)
            .bind(self.as_of)
    }

    /// The same parameters for the counts and statuses of the scorecards.
    pub(super) fn feedback(&self) -> FeedbackScope {
        FeedbackScope {
            organization: self.organization,
            units: self.units.clone(),
            from: self.from,
            end: self.end,
            as_of: self.as_of,
        }
    }

    /// Binds `$1` to `$5`.
    pub(super) fn bind<'q, T>(&self, query: Query<'q, T>) -> Query<'q, T> {
        query
            .bind(self.organization)
            .bind(self.units.clone())
            .bind(self.from)
            .bind(self.end)
            .bind(self.as_of)
    }
}

/// Computes the widgets of one dashboard.
pub async fn dashboard(
    snapshot: &mut AnalyticsSnapshot,
    request: &DashboardRequest,
) -> Result<Vec<Widget>, AnalyticsError> {
    let scope = Scope::new(snapshot, &request.units, request.period);
    match request.dashboard {
        Dashboard::Executive => executive(snapshot, &scope, request.period).await,
        Dashboard::JobsFunnel => jobs_funnel(snapshot, &scope, request.job).await,
        Dashboard::Sourcing => sourcing(snapshot, &scope).await,
        Dashboard::TalentPrivacy => talent_privacy(snapshot, &scope).await,
        Dashboard::Interviews => {
            interviews::widgets(snapshot, &scope, request.feedback_sla_hours).await
        }
        Dashboard::Offers => offers::widgets(snapshot, &scope).await,
    }
}

pub(super) fn decimal(text: Option<String>) -> Result<Option<Decimal2>, sqlx::Error> {
    text.map(|text| {
        text.parse()
            .map_err(|error| sqlx::Error::Decode(Box::new(error)))
    })
    .transpose()
}

pub(super) fn values<const N: usize>(
    entries: [(&str, MetricValue); N],
) -> BTreeMap<String, MetricValue> {
    entries
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

async fn count(
    snapshot: &mut AnalyticsSnapshot,
    scope: &Scope,
    key: &'static str,
    sql: &'static str,
) -> Result<i64, sqlx::Error> {
    let (n,): (i64,) = scope
        .bind(sqlx::query_as(sql))
        .bind(None::<Uuid>)
        .fetch_one(snapshot.statement(key))
        .await?;
    Ok(n)
}

pub(super) async fn duration(
    snapshot: &mut AnalyticsSnapshot,
    scope: &Scope,
    key: &'static str,
    unit: MeasureUnit,
    sql: &'static str,
) -> Result<Widget, sqlx::Error> {
    let (count, median, mean): (i64, Option<String>, Option<String>) = scope
        .bind(sqlx::query_as(sql))
        .fetch_one(snapshot.statement(key))
        .await?;
    Ok(widgets::duration(
        key,
        unit,
        count,
        decimal(median)?,
        decimal(mean)?,
    ))
}

/// A duration of the hires or the fills, whose statements also bind a job: every one.
async fn duration_of_jobs(
    snapshot: &mut AnalyticsSnapshot,
    scope: &Scope,
    key: &'static str,
    sql: &'static str,
) -> Result<Widget, sqlx::Error> {
    let (count, median, mean): (i64, Option<String>, Option<String>) = scope
        .bind(sqlx::query_as(sql))
        .bind(None::<Uuid>)
        .fetch_one(snapshot.statement(key))
        .await?;
    Ok(widgets::duration(
        key,
        MeasureUnit::Days,
        count,
        decimal(median)?,
        decimal(mean)?,
    ))
}

/// The organization funnel over the cohort: one row.
pub(super) const FUNNEL: &str = concat!(
    moves!(),
    r", progress AS (
    SELECT application_id, max(rank) AS rank
    FROM moves
    GROUP BY application_id
    HAVING bool_or(from_stage_id IS NULL AND moved_at < to_timestamp($4::float8 / 1000000))
)
SELECT r1, r2, r3, r4, r5,
       veytor_round2(r2 * 100, r1) AS p1, veytor_round2(r3 * 100, r2) AS p2,
       veytor_round2(r4 * 100, r3) AS p3, veytor_round2(r5 * 100, r4) AS p4, received
FROM (SELECT count(*) AS received,
             count(*) FILTER (WHERE rank >= 1) AS r1, count(*) FILTER (WHERE rank >= 2) AS r2,
             count(*) FILTER (WHERE rank >= 3) AS r3, count(*) FILTER (WHERE rank >= 4) AS r4,
             count(*) FILTER (WHERE rank >= 5) AS r5
      FROM progress) AS counted"
);

/// The cohort by ISO week of creation. The weeks are 7-day bins from a Monday, so the text of a
/// date is formatted once per week, not once per application.
pub(super) const APPLICATIONS_PER_WEEK: &str = concat!(
    stages!(),
    r")
SELECT to_char(week AT TIME ZONE 'UTC', 'YYYY-MM-DD'), count(*)
FROM stages s
CROSS JOIN LATERAL (
    SELECT date_bin('7 days', moved_at, timestamptz '2001-01-01 00:00:00+00') AS week
    FROM stage_transitions
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = s.business_unit_id
      AND to_stage_id = s.id AND from_stage_id IS NULL
      AND moved_at >= to_timestamp($3::float8 / 1000000)
      AND moved_at < to_timestamp($4::float8 / 1000000)
      AND moved_at <= to_timestamp($5::float8 / 1000000)
    OFFSET 0
) t
GROUP BY week"
);

/// The cohort's funnel and its size.
struct Cohort {
    funnel: Widget,
    received: i64,
}

async fn cohort_widgets(
    snapshot: &mut AnalyticsSnapshot,
    scope: &Scope,
) -> Result<Cohort, sqlx::Error> {
    let row = scope
        .bind_row(sqlx::query(FUNNEL))
        .bind(None::<Uuid>)
        .fetch_one(snapshot.statement("funnel"))
        .await?;
    let mut bars = Vec::with_capacity(ORGANIZATION_BARS.len());
    // The columns are the five counts, the four rates, then the size of the cohort.
    for (index, key) in ORGANIZATION_BARS.into_iter().enumerate() {
        let passthrough_rate = if index + 1 < ORGANIZATION_BARS.len() {
            decimal(row.try_get(ORGANIZATION_BARS.len() + index)?)?
        } else {
            None
        };
        bars.push(FunnelBar {
            key: key.to_owned(),
            stage_id: None,
            label: None,
            reached: row.try_get(index)?,
            passthrough_rate,
        });
    }
    Ok(Cohort {
        funnel: Widget::Funnel {
            key: "funnel".to_owned(),
            bars,
        },
        received: row.try_get("received")?,
    })
}

pub(super) const JOB_FUNNEL: &str = concat!(
    cohort!(),
    r#", bars AS (
    SELECT s.id, s.default_key, s.name, s.category, s.position,
           (SELECT count(*) FROM progress p
            WHERE p.hired_at IS NOT NULL
               OR (s.category = 'active' AND p.furthest >= s.position)) AS reached
    FROM stages s
    WHERE s.category = 'hired' OR (s.category = 'active' AND NOT s.archived)
)
SELECT b.id, b.default_key, b.name, b.position, b.category, b.reached,
       veytor_round2(lead(b.reached) OVER (ORDER BY b.category = 'hired', b.position) * 100, b.reached)
FROM jobs j
LEFT JOIN bars b ON true
WHERE /*tenant*/j.organization_id = $1 AND j.business_unit_id = ANY($2) AND j.id = $6
ORDER BY b.category = 'hired', b.position"#
);

type JobBarRow = (
    Option<Uuid>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<String>,
);

/// The funnel of one job of the units; `NotFound` when the job is not one of them.
async fn job_bars(
    snapshot: &mut AnalyticsSnapshot,
    scope: &Scope,
    job: JobId,
) -> Result<Vec<FunnelBar>, AnalyticsError> {
    let rows: Vec<JobBarRow> = scope
        .bind(sqlx::query_as(JOB_FUNNEL))
        .bind(job.as_uuid())
        .fetch_all(snapshot.statement("funnel"))
        .await?;
    if rows.is_empty() {
        return Err(AnalyticsError::NotFound);
    }
    let mut bars = Vec::with_capacity(rows.len());
    for (id, default_key, label, _, _, reached, rate) in rows {
        // A job without stages has one row of nulls.
        let (Some(id), Some(reached)) = (id, reached) else {
            continue;
        };
        bars.push(FunnelBar {
            key: default_key.unwrap_or_else(|| id.to_string()),
            stage_id: Some(id),
            label,
            reached,
            passthrough_rate: decimal(rate)?,
        });
    }
    Ok(bars)
}

pub(super) const HIRES: &str = concat!("WITH ", hires!(), " SELECT count(*) FROM hires");
pub(super) const TIME_TO_HIRE: &str = concat!(
    "WITH ",
    hires!(),
    r", times AS (
    SELECT floor(extract(epoch FROM h.hired_at) - extract(epoch FROM a.created_at)) AS seconds
    FROM hires h
    CROSS JOIN LATERAL (
        SELECT created_at FROM applications
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = h.business_unit_id
          AND job_id = h.job_id AND id = h.application_id
        LIMIT 1
    ) a
) ",
    duration_in!("86400", "times")
);
pub(super) const TIME_TO_FILL: &str =
    concat!("WITH ", fills!(), " ", duration_in!("86400", "fills"));
pub(super) const HIRES_PER_WEEK: &str = concat!(
    "WITH ",
    hires!(),
    r" SELECT to_char(date_trunc('week', hired_at AT TIME ZONE 'UTC'), 'YYYY-MM-DD'), count(*)
FROM hires GROUP BY 1"
);
pub(super) const OPEN_JOBS: &str = "
SELECT count(*) FROM jobs
WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2) AND status = 'open'";

/// The counts of a statement that gives `(Monday, count)` rows.
async fn counts_per_week(
    snapshot: &mut AnalyticsSnapshot,
    scope: &Scope,
    key: &'static str,
    sql: &'static str,
) -> Result<BTreeMap<String, i64>, sqlx::Error> {
    Ok(scope
        .bind(sqlx::query_as::<_, (String, i64)>(sql))
        .bind(None::<Uuid>)
        .fetch_all(snapshot.statement(key))
        .await?
        .into_iter()
        .collect())
}

fn weekly(key: &str, period: Period, counted: &BTreeMap<String, i64>) -> Widget {
    Widget::Series {
        key: key.to_owned(),
        unit: MeasureUnit::Count,
        points: weeks(period)
            .map(|(monday, partial)| {
                let week_start = monday.to_string();
                SeriesPoint {
                    value: counted.get(&week_start).copied().unwrap_or(0),
                    week_start,
                    partial,
                }
            })
            .collect(),
    }
}

/// The Monday of every ISO week the period touches, and whether the period holds only part of
/// that week.
pub(super) fn weeks(period: Period) -> impl Iterator<Item = (jiff::civil::Date, bool)> {
    let first: Timestamp = period.from_instant();
    let offset = i32::from(period.from.weekday().to_monday_zero_offset());
    let monday = first - (offset * 24).hours();
    let end = period.end();
    std::iter::successors(Some(monday), move |monday| Some(*monday + (7 * 24).hours()))
        .take_while(move |monday| *monday < end)
        .map(move |monday| {
            let day = monday.to_zoned(jiff::tz::TimeZone::UTC).date();
            let partial = midnight(day) < first || monday + (7 * 24).hours() > end;
            (day, partial)
        })
}

async fn executive(
    snapshot: &mut AnalyticsSnapshot,
    scope: &Scope,
    period: Period,
) -> Result<Vec<Widget>, AnalyticsError> {
    let (open_jobs,): (i64,) = sqlx::query_as(OPEN_JOBS)
        .bind(scope.organization)
        .bind(scope.units.clone())
        .fetch_one(snapshot.statement("open_jobs"))
        .await?;
    let hires = count(snapshot, scope, "hires", HIRES).await?;
    let time_to_hire = duration_of_jobs(snapshot, scope, "time_to_hire", TIME_TO_HIRE).await?;
    let time_to_fill = duration_of_jobs(snapshot, scope, "time_to_fill", TIME_TO_FILL).await?;
    let acceptance = offers::outcomes(snapshot, scope, "offer_acceptance_rate").await?;
    let cohort = cohort_widgets(snapshot, scope).await?;
    let applied = counts_per_week(
        snapshot,
        scope,
        "applications_per_week",
        APPLICATIONS_PER_WEEK,
    )
    .await?;
    let hired = counts_per_week(snapshot, scope, "hires_per_week", HIRES_PER_WEEK).await?;
    Ok(vec![
        count_kpi("open_jobs", open_jobs),
        count_kpi("applications_received", cohort.received),
        count_kpi("hires", hires),
        time_to_hire,
        time_to_fill,
        acceptance.rate,
        cohort.funnel,
        weekly("applications_per_week", period, &applied),
        weekly("hires_per_week", period, &hired),
    ])
}

pub(super) const JOBS: &str = concat!(
    created_and_reached!(),
    ", ",
    fills!(),
    r#", fill_times AS (
    SELECT job_id, array_agg(seconds ORDER BY seconds) AS sorted, count(*) AS n
    FROM fills GROUP BY job_id
), counted AS (
    SELECT c.job_id, count(*) AS applications, count(*) FILTER (WHERE r.rank = 5) AS hires,
           count(*) FILTER (WHERE r.rank >= 3) AS interview
    FROM created c
    LEFT JOIN reached r ON r.application_id = c.application_id
    GROUP BY c.job_id
), openings AS (
    SELECT job_id, count(*) AS open FROM job_openings
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2) AND status = 'open'
    GROUP BY job_id
)
SELECT j.id, j.title, j.status, coalesce(c.applications, 0), coalesce(c.hires, 0),
       veytor_round2(coalesce(c.interview, 0) * 100, coalesce(c.applications, 0)),
       veytor_round2(f.sorted[(f.n + 1) / 2] + f.sorted[f.n / 2 + 1], 2 * 86400),
       coalesce(o.open, 0)
FROM jobs j
LEFT JOIN counted c ON c.job_id = j.id
LEFT JOIN fill_times f ON f.job_id = j.id
LEFT JOIN openings o ON o.job_id = j.id
WHERE /*tenant*/j.organization_id = $1 AND j.business_unit_id = ANY($2)
  AND (j.status = 'open' OR c.applications > 0)
ORDER BY coalesce(c.applications, 0) DESC, j.title COLLATE "C", j.id
LIMIT 500"#
);

type JobRow = (
    Uuid,
    String,
    String,
    i64,
    i64,
    Option<String>,
    Option<String>,
    i64,
);

async fn jobs_funnel(
    snapshot: &mut AnalyticsSnapshot,
    scope: &Scope,
    job: Option<JobId>,
) -> Result<Vec<Widget>, AnalyticsError> {
    let funnel = match job {
        Some(job) => Widget::Funnel {
            key: "funnel".to_owned(),
            bars: job_bars(snapshot, scope, job).await?,
        },
        None => cohort_widgets(snapshot, scope).await?.funnel,
    };
    let rows: Vec<JobRow> = scope
        .bind(sqlx::query_as(JOBS))
        .bind(None::<Uuid>)
        .fetch_all(snapshot.statement("jobs"))
        .await?;
    let mut jobs = Vec::with_capacity(rows.len());
    for (id, title, status, applications, hires, to_interview, time_to_fill, open) in rows {
        jobs.push(BreakdownRow {
            key: id.to_string(),
            label: Some(title),
            values: values([
                ("status", MetricValue::Text(status)),
                ("applications", MetricValue::Count(applications)),
                ("hires", MetricValue::Count(hires)),
                (
                    "passthrough_to_interview",
                    MetricValue::Decimal(decimal(to_interview)?),
                ),
                ("time_to_fill", MetricValue::Decimal(decimal(time_to_fill)?)),
                ("open_openings", MetricValue::Count(open)),
            ]),
        });
    }
    Ok(vec![
        funnel,
        Widget::Breakdown {
            key: "jobs".to_owned(),
            rows: jobs,
            drillable: true,
        },
    ])
}

/// The cohort by source. A hired stage ranks 5 and no other stage does, so rank 5 is a hire.
///
/// The source is on the application, so the cohort is read there: `created_at` is the time of the
/// creation transition (ADR 0021 A1).
pub(super) const SOURCES: &str = concat!(
    stages!(),
    "), ",
    reached!(),
    // `OFFSET 0` keeps the applications one read: the planner underestimates the cohort and would
    // look up every application by its key.
    r#"
SELECT a.source COLLATE "C", sum(n)::bigint,
       coalesce(sum(n) FILTER (WHERE rank >= 3), 0)::bigint,
       coalesce(sum(n) FILTER (WHERE rank = 5), 0)::bigint,
       veytor_round2(coalesce(sum(n) FILTER (WHERE rank = 5), 0) * 100, sum(n)),
       veytor_round2(coalesce(sum(n) FILTER (WHERE rank = 5), 0) * 100,
                     sum(coalesce(sum(n) FILTER (WHERE rank = 5), 0)) OVER ())
FROM (
    SELECT a.source, r.rank, count(*) AS n
    FROM (
        SELECT id, source FROM applications
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2)
          AND created_at >= to_timestamp($3::float8 / 1000000)
          AND created_at < to_timestamp($4::float8 / 1000000)
          AND created_at <= to_timestamp($5::float8 / 1000000)
        OFFSET 0
    ) a
    LEFT JOIN reached r ON r.application_id = a.id
    GROUP BY a.source, r.rank
) a
GROUP BY a.source COLLATE "C"
ORDER BY a.source COLLATE "C""#
);

type SourceRow = (String, i64, i64, i64, Option<String>, Option<String>);

/// The row of the `job_board` applications without a board. No `source_detail` can be this.
pub(super) const UNKNOWN_BOARD: &str = "(unknown)";

/// The `job_board` row of [`SOURCES`] split by `source_detail` (spec §7.5). A board's share is of
/// the hires of every source.
pub(super) const JOB_BOARDS: &str = concat!(
    stages!(),
    "), ",
    reached!(),
    r#"
SELECT detail COLLATE "C", applications, interview, hires,
       veytor_round2(hires * 100, applications), veytor_round2(hires * 100, all_hires)
FROM (
    SELECT source, detail, sum(n)::bigint AS applications,
           coalesce(sum(n) FILTER (WHERE rank >= 3), 0)::bigint AS interview,
           coalesce(sum(n) FILTER (WHERE rank = 5), 0)::bigint AS hires,
           sum(coalesce(sum(n) FILTER (WHERE rank = 5), 0)) OVER () AS all_hires
    FROM (
        SELECT a.source, a.source_detail AS detail, r.rank, count(*) AS n
        FROM (
            SELECT id, source, source_detail FROM applications
            WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2)
              AND created_at >= to_timestamp($3::float8 / 1000000)
              AND created_at < to_timestamp($4::float8 / 1000000)
              AND created_at <= to_timestamp($5::float8 / 1000000)
            OFFSET 0
        ) a
        LEFT JOIN reached r ON r.application_id = a.id
        GROUP BY a.source, a.source_detail, r.rank
    ) ranked
    GROUP BY source, detail
) split
WHERE source = 'job_board'
ORDER BY detail COLLATE "C""#
);

type BoardRow = (
    Option<String>,
    i64,
    i64,
    i64,
    Option<String>,
    Option<String>,
);

async fn job_boards(
    snapshot: &mut AnalyticsSnapshot,
    scope: &Scope,
) -> Result<Widget, sqlx::Error> {
    let boards: Vec<BoardRow> = scope
        .bind(sqlx::query_as(JOB_BOARDS))
        .bind(None::<Uuid>)
        .fetch_all(snapshot.statement("job_boards"))
        .await?;
    let mut rows = Vec::with_capacity(boards.len());
    for (board, applications, interview, hires, conversion, share) in boards {
        rows.push(BreakdownRow {
            key: board.clone().unwrap_or_else(|| UNKNOWN_BOARD.to_owned()),
            label: board,
            values: source_values(applications, interview, hires, conversion, share)?,
        });
    }
    Ok(widgets::breakdown("job_boards", rows, true))
}

/// The columns of a row of `sources` and of `job_boards`.
fn source_values(
    applications: i64,
    interview: i64,
    hires: i64,
    conversion: Option<String>,
    share: Option<String>,
) -> Result<BTreeMap<String, MetricValue>, sqlx::Error> {
    Ok(values([
        ("applications", MetricValue::Count(applications)),
        ("reached_interview", MetricValue::Count(interview)),
        ("hires", MetricValue::Count(hires)),
        (
            "conversion_rate",
            MetricValue::Decimal(decimal(conversion)?),
        ),
        ("share_of_hires", MetricValue::Decimal(decimal(share)?)),
    ]))
}

async fn sources(
    snapshot: &mut AnalyticsSnapshot,
    scope: &Scope,
) -> Result<Vec<SourceRow>, sqlx::Error> {
    scope
        .bind(sqlx::query_as(SOURCES))
        .bind(None::<Uuid>)
        .fetch_all(snapshot.statement("sources"))
        .await
}

async fn sourcing(
    snapshot: &mut AnalyticsSnapshot,
    scope: &Scope,
) -> Result<Vec<Widget>, AnalyticsError> {
    let mut rows = Vec::new();
    let mut hired = Vec::new();
    for (source, applications, interview, hires, conversion, share) in
        sources(snapshot, scope).await?
    {
        hired.push(BreakdownRow {
            key: source.clone(),
            label: None,
            values: values([("hires", MetricValue::Count(hires))]),
        });
        rows.push(BreakdownRow {
            key: source,
            label: None,
            values: source_values(applications, interview, hires, conversion, share)?,
        });
    }
    // `sources` and `hires_by_source` are one aggregate of the cohort, so they are one statement.
    Ok(vec![
        Widget::Breakdown {
            key: "sources".to_owned(),
            rows,
            drillable: true,
        },
        job_boards(snapshot, scope).await?,
        Widget::Breakdown {
            key: "hires_by_source".to_owned(),
            rows: hired,
            drillable: true,
        },
    ])
}

/// The active consents of `as_of` (`$3` the period start, `$4` its end, `$5` `as_of`), and what
/// the ledger recorded in the period. The talent pool and the `active` counts come from one pass
/// over `veytor_active_consents`, the set-based form of the consent predicate (ADR 0012 §5),
/// grouped once per candidate.
pub(super) const CONSENTS: &str = "
WITH purposes (purpose, ordinal) AS (
    VALUES ('ai_scoring', 1), ('interview_recording', 2), ('talent_pool', 3)
), people AS (
    SELECT bool_or(purpose = 'ai_scoring') AS ai,
           bool_or(purpose = 'interview_recording') AS recording,
           bool_or(purpose = 'talent_pool') AS pool
    FROM veytor_active_consents($1, $2, to_timestamp($5::float8 / 1000000))
    GROUP BY candidate_id
), counted AS (
    SELECT count(*) FILTER (WHERE ai) AS ai, count(*) FILTER (WHERE recording) AS recording,
           count(*) FILTER (WHERE pool) AS pool,
           count(*) FILTER (WHERE ai AND pool) AS talent_pool_size
    FROM people
), recorded AS (
    SELECT purpose, count(*) FILTER (WHERE action = 'granted') AS granted,
           count(*) FILTER (WHERE action = 'withdrawn') AS withdrawn,
           count(*) FILTER (WHERE action = 'expired') AS expired
    FROM privacy_consents
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2)
      AND occurred_at >= to_timestamp($3::float8 / 1000000) AND occurred_at < to_timestamp($4::float8 / 1000000)
      AND occurred_at <= to_timestamp($5::float8 / 1000000)
    GROUP BY purpose
)
SELECT p.purpose,
       CASE p.purpose WHEN 'ai_scoring' THEN c.ai WHEN 'talent_pool' THEN c.pool
            ELSE c.recording END,
       coalesce(r.granted, 0), coalesce(r.withdrawn, 0), coalesce(r.expired, 0),
       c.talent_pool_size
FROM purposes p
CROSS JOIN counted c
LEFT JOIN recorded r ON r.purpose = p.purpose
ORDER BY p.ordinal";

pub(super) const PRIVACY_REQUESTS: &str = "
WITH kinds (kind, ordinal) AS (
    VALUES ('export', 1), ('erasure', 2), ('human_review', 3), ('dispute', 4)
), requests AS (
    SELECT kind, status, due_at, completed_at,
           created_at >= to_timestamp($3::float8 / 1000000) AND created_at < to_timestamp($4::float8 / 1000000)
               AND created_at <= to_timestamp($5::float8 / 1000000) AS opened_in_period,
           status = 'completed' AND completed_at >= to_timestamp($3::float8 / 1000000)
               AND completed_at < to_timestamp($4::float8 / 1000000)
               AND completed_at <= to_timestamp($5::float8 / 1000000) AS completed_in_period
    FROM privacy_requests
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2)
        AND (status <> 'open' OR origin IS DISTINCT FROM 'portal_export')
), counted AS (
    SELECT kind,
           count(*) FILTER (WHERE opened_in_period) AS opened,
           count(*) FILTER (WHERE completed_in_period) AS completed,
           count(*) FILTER (WHERE status = 'open') AS open,
           count(*) FILTER (WHERE status = 'open' AND due_at < to_timestamp($5::float8 / 1000000)) AS overdue,
           count(*) FILTER (WHERE completed_in_period AND completed_at <= due_at) AS on_time
    FROM requests GROUP BY kind
)
SELECT k.kind, coalesce(c.opened, 0), coalesce(c.completed, 0), coalesce(c.open, 0),
       coalesce(c.overdue, 0), veytor_round2(c.on_time * 100, c.completed)
FROM kinds k
LEFT JOIN counted c ON c.kind = k.kind
ORDER BY k.ordinal";

pub(super) const LEGAL_HOLDS: &str = "
SELECT count(*) FROM privacy_requests
WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2)
  AND kind = 'erasure' AND status = 'scheduled'";
pub(super) const ANONYMIZED: &str = "
SELECT count(*) FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2)
  AND anonymized_at >= to_timestamp($3::float8 / 1000000) AND anonymized_at < to_timestamp($4::float8 / 1000000)
  AND anonymized_at <= to_timestamp($5::float8 / 1000000)";
pub(super) const RETENTION_BACKLOG: &str = "
SELECT count(*) FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2)
  AND anonymized_at IS NULL AND retention_until < to_timestamp($3::float8 / 1000000)";
pub(super) const OBJECT_DELETION_BACKLOG: &str = "
SELECT count(*) FROM object_deletions
WHERE /*tenant*/organization_id = $1 AND due_at < to_timestamp($2::float8 / 1000000)";

/// `talent_privacy` covers every unit of the organization; the caller passes them all.
async fn talent_privacy(
    snapshot: &mut AnalyticsSnapshot,
    scope: &Scope,
) -> Result<Vec<Widget>, AnalyticsError> {
    let day_ago = (snapshot.as_of() - 24.hours()).as_microsecond();

    let consents: Vec<(String, i64, i64, i64, i64, i64)> = scope
        .bind(sqlx::query_as(CONSENTS))
        .fetch_all(snapshot.statement("consents"))
        .await?;
    // Every row repeats the size of the pool.
    let pool_size = consents.first().map_or(0, |row| row.5);
    let consents = consents
        .into_iter()
        .map(
            |(purpose, active, granted, withdrawn, expired, _)| BreakdownRow {
                key: purpose,
                label: None,
                values: values([
                    ("active", MetricValue::Count(active)),
                    ("granted", MetricValue::Count(granted)),
                    ("withdrawn", MetricValue::Count(withdrawn)),
                    ("expired", MetricValue::Count(expired)),
                ]),
            },
        )
        .collect();

    type RequestRow = (String, i64, i64, i64, i64, Option<String>);
    let rows: Vec<RequestRow> = scope
        .bind(sqlx::query_as(PRIVACY_REQUESTS))
        .fetch_all(snapshot.statement("privacy_requests"))
        .await?;
    let mut requests = Vec::with_capacity(rows.len());
    for (kind, opened, completed, open, overdue, on_time) in rows {
        requests.push(BreakdownRow {
            key: kind,
            label: None,
            values: values([
                ("opened", MetricValue::Count(opened)),
                ("completed", MetricValue::Count(completed)),
                ("open", MetricValue::Count(open)),
                ("overdue", MetricValue::Count(overdue)),
                ("on_time_rate", MetricValue::Decimal(decimal(on_time)?)),
            ]),
        });
    }

    let (holds,): (i64,) = sqlx::query_as(LEGAL_HOLDS)
        .bind(scope.organization)
        .bind(scope.units.clone())
        .fetch_one(snapshot.statement("legal_holds"))
        .await?;
    let (anonymized,): (i64,) = scope
        .bind(sqlx::query_as(ANONYMIZED))
        .fetch_one(snapshot.statement("anonymized"))
        .await?;
    let (retention,): (i64,) = sqlx::query_as(RETENTION_BACKLOG)
        .bind(scope.organization)
        .bind(scope.units.clone())
        .bind(day_ago)
        .fetch_one(snapshot.statement("retention_backlog"))
        .await?;
    let (deletions,): (i64,) = sqlx::query_as(OBJECT_DELETION_BACKLOG)
        .bind(scope.organization)
        .bind(day_ago)
        .fetch_one(snapshot.statement("object_deletion_backlog"))
        .await?;

    Ok(vec![
        count_kpi("talent_pool_size", pool_size),
        Widget::Breakdown {
            key: "consents".to_owned(),
            rows: consents,
            drillable: false,
        },
        Widget::Breakdown {
            key: "privacy_requests".to_owned(),
            rows: requests,
            drillable: false,
        },
        count_kpi("legal_holds", holds),
        count_kpi("anonymized", anonymized),
        count_kpi("retention_backlog", retention),
        count_kpi("object_deletion_backlog", deletions),
    ])
}
