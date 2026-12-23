//! The four dashboards of S1 (spec §7.3 to §7.5 and §7.8), one statement per widget.

use std::collections::BTreeMap;

use jiff::{Timestamp, ToSpan};
use sqlx::postgres::PgArguments;
use sqlx::query::QueryAs;
use sqlx::{Postgres, Row};
use uuid::Uuid;

use super::period::midnight;
use super::sql::{cohort, duration_in_days, fills, hires};
use super::{
    AnalyticsError, AnalyticsSnapshot, BreakdownRow, Decimal2, FunnelBar, MeasureUnit, MetricValue,
    Period, SeriesPoint, Widget,
};
use crate::ids::{BusinessUnitId, JobId};

/// The keys of the organization funnel, in order (spec §6.5).
pub(super) const ORGANIZATION_BARS: [&str; 5] =
    ["applied", "screening", "interview", "offer", "hired"];

/// A dashboard of S1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dashboard {
    Executive,
    JobsFunnel,
    Sourcing,
    TalentPrivacy,
}

impl Dashboard {
    pub const ALL: [Self; 4] = [
        Self::Executive,
        Self::JobsFunnel,
        Self::Sourcing,
        Self::TalentPrivacy,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Executive => "executive",
            Self::JobsFunnel => "jobs_funnel",
            Self::Sourcing => "sourcing",
            Self::TalentPrivacy => "talent_privacy",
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
}

/// The parameters every statement binds.
pub(super) struct Scope {
    organization: Uuid,
    units: Vec<Uuid>,
    from: String,
    end: String,
    as_of: String,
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
            from: period.from_instant().to_string(),
            end: period.end().to_string(),
            as_of: snapshot.as_of().to_string(),
        }
    }

    /// Binds `$1` to `$5`.
    pub(super) fn bind<'q, T>(&self, query: Query<'q, T>) -> Query<'q, T> {
        query
            .bind(self.organization)
            .bind(self.units.clone())
            .bind(self.from.clone())
            .bind(self.end.clone())
            .bind(self.as_of.clone())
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
    }
}

pub(super) fn decimal(text: Option<String>) -> Result<Option<Decimal2>, sqlx::Error> {
    text.map(|text| {
        text.parse()
            .map_err(|error| sqlx::Error::Decode(Box::new(error)))
    })
    .transpose()
}

fn kpi(key: &str, value: i64) -> Widget {
    Widget::Kpi {
        key: key.to_owned(),
        value: MetricValue::Count(value),
        unit: MeasureUnit::Count,
        numerator: None,
        denominator: None,
    }
}

fn values<const N: usize>(entries: [(&str, MetricValue); N]) -> BTreeMap<String, MetricValue> {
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

async fn duration(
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
    Ok(Widget::Duration {
        key: key.to_owned(),
        unit: MeasureUnit::Days,
        median: decimal(median)?,
        mean: decimal(mean)?,
        count,
    })
}

pub(super) const ORGANIZATION_FUNNEL: &str = concat!(
    cohort!(),
    r"
SELECT r1, r2, r3, r4, r5,
       veytor_round2(r2 * 100, r1), veytor_round2(r3 * 100, r2),
       veytor_round2(r4 * 100, r3), veytor_round2(r5 * 100, r4)
FROM (SELECT count(*) FILTER (WHERE rank >= 1) AS r1, count(*) FILTER (WHERE rank >= 2) AS r2,
             count(*) FILTER (WHERE rank >= 3) AS r3, count(*) FILTER (WHERE rank >= 4) AS r4,
             count(*) FILTER (WHERE rank >= 5) AS r5
      FROM progress) AS reached"
);

async fn organization_funnel(
    snapshot: &mut AnalyticsSnapshot,
    scope: &Scope,
) -> Result<Widget, sqlx::Error> {
    let row = sqlx::query(ORGANIZATION_FUNNEL)
        .bind(scope.organization)
        .bind(scope.units.clone())
        .bind(scope.from.clone())
        .bind(scope.end.clone())
        .bind(scope.as_of.clone())
        .bind(None::<Uuid>)
        .fetch_one(snapshot.statement("funnel"))
        .await?;
    let mut bars = Vec::with_capacity(ORGANIZATION_BARS.len());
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
    Ok(Widget::Funnel {
        key: "funnel".to_owned(),
        bars,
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

/// A bar of a job's funnel with what the drill-down needs of its stage.
pub(super) struct JobBar {
    pub(super) bar: FunnelBar,
    pub(super) position: String,
    pub(super) hired: bool,
}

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
pub(super) async fn job_bars(
    snapshot: &mut AnalyticsSnapshot,
    scope: &Scope,
    job: JobId,
) -> Result<Vec<JobBar>, AnalyticsError> {
    let rows: Vec<JobBarRow> = scope
        .bind(sqlx::query_as(JOB_FUNNEL))
        .bind(job.as_uuid())
        .fetch_all(snapshot.statement("funnel"))
        .await?;
    if rows.is_empty() {
        return Err(AnalyticsError::NotFound);
    }
    let mut bars = Vec::with_capacity(rows.len());
    for (id, default_key, label, position, category, reached, rate) in rows {
        // A job without stages has one row of nulls.
        let (Some(id), Some(position), Some(category), Some(reached)) =
            (id, position, category, reached)
        else {
            continue;
        };
        bars.push(JobBar {
            bar: FunnelBar {
                key: default_key.unwrap_or_else(|| id.to_string()),
                stage_id: Some(id),
                label,
                reached,
                passthrough_rate: decimal(rate)?,
            },
            position,
            hired: category == "hired",
        });
    }
    Ok(bars)
}

pub(super) const APPLICATIONS_RECEIVED: &str = concat!(cohort!(), " SELECT count(*) FROM progress");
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
    duration_in_days!("times")
);
pub(super) const TIME_TO_FILL: &str = concat!("WITH ", fills!(), " ", duration_in_days!("fills"));
pub(super) const APPLICATIONS_PER_WEEK: &str = concat!(
    cohort!(),
    r" SELECT to_char(date_trunc('week', created_at AT TIME ZONE 'UTC'), 'YYYY-MM-DD'), count(*)
FROM progress GROUP BY 1"
);
pub(super) const HIRES_PER_WEEK: &str = concat!(
    "WITH ",
    hires!(),
    r" SELECT to_char(date_trunc('week', hired_at AT TIME ZONE 'UTC'), 'YYYY-MM-DD'), count(*)
FROM hires GROUP BY 1"
);
pub(super) const OPEN_JOBS: &str = "
SELECT count(*) FROM jobs
WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2) AND status = 'open'";

async fn weekly(
    snapshot: &mut AnalyticsSnapshot,
    scope: &Scope,
    period: Period,
    key: &'static str,
    sql: &'static str,
) -> Result<Widget, sqlx::Error> {
    let counted: BTreeMap<String, i64> = scope
        .bind(sqlx::query_as::<_, (String, i64)>(sql))
        .bind(None::<Uuid>)
        .fetch_all(snapshot.statement(key))
        .await?
        .into_iter()
        .collect();
    Ok(Widget::Series {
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
    })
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
    Ok(vec![
        kpi("open_jobs", open_jobs),
        kpi(
            "applications_received",
            count(
                snapshot,
                scope,
                "applications_received",
                APPLICATIONS_RECEIVED,
            )
            .await?,
        ),
        kpi("hires", count(snapshot, scope, "hires", HIRES).await?),
        duration(snapshot, scope, "time_to_hire", TIME_TO_HIRE).await?,
        duration(snapshot, scope, "time_to_fill", TIME_TO_FILL).await?,
        organization_funnel(snapshot, scope).await?,
        weekly(
            snapshot,
            scope,
            period,
            "applications_per_week",
            APPLICATIONS_PER_WEEK,
        )
        .await?,
        weekly(snapshot, scope, period, "hires_per_week", HIRES_PER_WEEK).await?,
    ])
}

pub(super) const JOBS: &str = concat!(
    cohort!(),
    ", ",
    fills!(),
    r#", fill_times AS (
    SELECT job_id, array_agg(seconds ORDER BY seconds) AS sorted, count(*) AS n
    FROM fills GROUP BY job_id
), counted AS (
    SELECT job_id, count(*) AS applications, count(hired_at) AS hires,
           count(*) FILTER (WHERE rank >= 3) AS interview
    FROM progress GROUP BY job_id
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
            bars: job_bars(snapshot, scope, job)
                .await?
                .into_iter()
                .map(|bar| bar.bar)
                .collect(),
        },
        None => organization_funnel(snapshot, scope).await?,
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

pub(super) const SOURCES: &str = concat!(
    cohort!(),
    r#"
SELECT a.source, count(*), count(*) FILTER (WHERE p.rank >= 3), count(p.hired_at),
       veytor_round2(count(p.hired_at) * 100, count(*)),
       veytor_round2(count(p.hired_at) * 100, sum(count(p.hired_at)) OVER ())
FROM progress p
CROSS JOIN LATERAL (
    SELECT source FROM applications
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = p.business_unit_id
      AND job_id = p.job_id AND id = p.application_id
    LIMIT 1
) a
GROUP BY a.source
ORDER BY a.source COLLATE "C""#
);

type SourceRow = (String, i64, i64, i64, Option<String>, Option<String>);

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
            values: values([
                ("applications", MetricValue::Count(applications)),
                ("reached_interview", MetricValue::Count(interview)),
                ("hires", MetricValue::Count(hires)),
                (
                    "conversion_rate",
                    MetricValue::Decimal(decimal(conversion)?),
                ),
                ("share_of_hires", MetricValue::Decimal(decimal(share)?)),
            ]),
        });
    }
    // Both widgets are one aggregate of the cohort, so they are one statement.
    Ok(vec![
        Widget::Breakdown {
            key: "sources".to_owned(),
            rows,
            drillable: true,
        },
        Widget::Breakdown {
            key: "hires_by_source".to_owned(),
            rows: hired,
            drillable: true,
        },
    ])
}

pub(super) const TALENT_POOL: &str = "
SELECT count(*) FROM candidates c
WHERE /*tenant*/c.organization_id = $1 AND c.business_unit_id = ANY($2)
  AND c.anonymized_at IS NULL
  AND (SELECT count(*) FROM (VALUES ('talent_pool'), ('ai_scoring')) AS needed (purpose)
       CROSS JOIN LATERAL (
           SELECT id FROM privacy_consents
           WHERE /*tenant*/organization_id = $1 AND business_unit_id = c.business_unit_id
             AND candidate_id = c.id AND purpose = needed.purpose
           ORDER BY occurred_at DESC, id DESC LIMIT 1
       ) latest
       WHERE talvoro_consent_active($1, c.business_unit_id, c.id, needed.purpose, latest.id,
                                    $3::text::timestamptz)) = 2";

pub(super) const CONSENTS: &str = "
WITH purposes (purpose, ordinal) AS (
    VALUES ('ai_scoring', 1), ('interview_recording', 2), ('talent_pool', 3)
), active AS (
    SELECT p.purpose, count(*) AS n
    FROM candidates c
    CROSS JOIN purposes p
    CROSS JOIN LATERAL (
        SELECT id FROM privacy_consents
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = c.business_unit_id
          AND candidate_id = c.id AND purpose = p.purpose
        ORDER BY occurred_at DESC, id DESC LIMIT 1
    ) latest
    WHERE /*tenant*/c.organization_id = $1 AND c.business_unit_id = ANY($2)
      AND talvoro_consent_active($1, c.business_unit_id, c.id, p.purpose, latest.id,
                                 $5::text::timestamptz)
    GROUP BY p.purpose
), recorded AS (
    SELECT purpose, count(*) FILTER (WHERE action = 'granted') AS granted,
           count(*) FILTER (WHERE action = 'withdrawn') AS withdrawn,
           count(*) FILTER (WHERE action = 'expired') AS expired
    FROM privacy_consents
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2)
      AND occurred_at >= $3::text::timestamptz AND occurred_at < $4::text::timestamptz
      AND occurred_at <= $5::text::timestamptz
    GROUP BY purpose
)
SELECT p.purpose, coalesce(a.n, 0), coalesce(r.granted, 0), coalesce(r.withdrawn, 0),
       coalesce(r.expired, 0)
FROM purposes p
LEFT JOIN active a ON a.purpose = p.purpose
LEFT JOIN recorded r ON r.purpose = p.purpose
ORDER BY p.ordinal";

pub(super) const PRIVACY_REQUESTS: &str = "
WITH kinds (kind, ordinal) AS (
    VALUES ('export', 1), ('erasure', 2), ('human_review', 3), ('dispute', 4)
), requests AS (
    SELECT kind, status, due_at, completed_at,
           created_at >= $3::text::timestamptz AND created_at < $4::text::timestamptz
               AND created_at <= $5::text::timestamptz AS opened_in_period,
           status = 'completed' AND completed_at >= $3::text::timestamptz
               AND completed_at < $4::text::timestamptz
               AND completed_at <= $5::text::timestamptz AS completed_in_period
    FROM privacy_requests
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2)
), counted AS (
    SELECT kind,
           count(*) FILTER (WHERE opened_in_period) AS opened,
           count(*) FILTER (WHERE completed_in_period) AS completed,
           count(*) FILTER (WHERE status = 'open') AS open,
           count(*) FILTER (WHERE status = 'open' AND due_at < $5::text::timestamptz) AS overdue,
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
  AND anonymized_at >= $3::text::timestamptz AND anonymized_at < $4::text::timestamptz
  AND anonymized_at <= $5::text::timestamptz";
pub(super) const RETENTION_BACKLOG: &str = "
SELECT count(*) FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = ANY($2)
  AND anonymized_at IS NULL AND retention_until < $3::text::timestamptz";
pub(super) const OBJECT_DELETION_BACKLOG: &str = "
SELECT count(*) FROM object_deletions
WHERE /*tenant*/organization_id = $1 AND due_at < $2::text::timestamptz";

/// `talent_privacy` covers every unit of the organization; the caller passes them all.
async fn talent_privacy(
    snapshot: &mut AnalyticsSnapshot,
    scope: &Scope,
) -> Result<Vec<Widget>, AnalyticsError> {
    let day_ago = (snapshot.as_of() - 24.hours()).to_string();

    let (pool_size,): (i64,) = sqlx::query_as(TALENT_POOL)
        .bind(scope.organization)
        .bind(scope.units.clone())
        .bind(scope.as_of.clone())
        .fetch_one(snapshot.statement("talent_pool_size"))
        .await?;

    let consents: Vec<(String, i64, i64, i64, i64)> = scope
        .bind(sqlx::query_as(CONSENTS))
        .fetch_all(snapshot.statement("consents"))
        .await?;
    let consents = consents
        .into_iter()
        .map(
            |(purpose, active, granted, withdrawn, expired)| BreakdownRow {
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
        .bind(day_ago.clone())
        .fetch_one(snapshot.statement("retention_backlog"))
        .await?;
    let (deletions,): (i64,) = sqlx::query_as(OBJECT_DELETION_BACKLOG)
        .bind(scope.organization)
        .bind(day_ago)
        .fetch_one(snapshot.statement("object_deletion_backlog"))
        .await?;

    Ok(vec![
        kpi("talent_pool_size", pool_size),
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
        kpi("legal_holds", holds),
        kpi("anonymized", anonymized),
        kpi("retention_backlog", retention),
        kpi("object_deletion_backlog", deletions),
    ])
}
