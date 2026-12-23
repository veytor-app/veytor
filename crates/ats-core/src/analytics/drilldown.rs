//! The applications behind a bar (spec §7.9): the bar's own set, paged by
//! `(event_at, application_id)`.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::Timestamp;
use jiff::civil::date;
use uuid::Uuid;

use super::dashboards::{ORGANIZATION_BARS, Scope, job_bars};
use super::period::midnight;
use super::sql::cohort;
use super::{AnalyticsError, AnalyticsSnapshot, Dashboard, DashboardRequest};
use crate::repo::applications::Cursor;

/// The application sources a breakdown row can name.
const SOURCES: [&str; 6] = [
    "staff",
    "career_site",
    "job_board",
    "referral",
    "email",
    "talent_rediscovery",
];

/// The column of a breakdown, or the part of a funnel bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Measure {
    Reached,
    MovedOn,
    DidNotMoveOn,
    Applications,
    ReachedInterview,
    Hires,
}

impl Measure {
    pub const ALL: [Self; 6] = [
        Self::Reached,
        Self::MovedOn,
        Self::DidNotMoveOn,
        Self::Applications,
        Self::ReachedInterview,
        Self::Hires,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reached => "reached",
            Self::MovedOn => "moved_on",
            Self::DidNotMoveOn => "did_not_move_on",
            Self::Applications => "applications",
            Self::ReachedInterview => "reached_interview",
            Self::Hires => "hires",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.as_str() == value)
    }
}

/// One page of the list behind a bar.
#[derive(Debug, Clone)]
pub struct DrilldownRequest {
    pub filters: DashboardRequest,
    pub widget: String,
    pub bar: String,
    pub measure: Option<Measure>,
    pub cursor: Option<Cursor>,
    pub limit: u16,
}

/// Decodes the cursor of a drill-down page; `None` when it is not one.
pub fn decode_cursor(text: &str) -> Option<Cursor> {
    // No application has an event before year 1, and PostgreSQL does not read such a time.
    Cursor::decode(text).filter(|cursor| cursor.entered_at >= midnight(date(1, 1, 1)))
}

fn encode_cursor(event_micros: i64, application: Uuid) -> String {
    let mut bytes = [0; 24];
    bytes[..8].copy_from_slice(&event_micros.to_be_bytes());
    bytes[8..].copy_from_slice(application.as_bytes());
    URL_SAFE_NO_PAD.encode(bytes)
}

/// One application of a bar. The name is as stored: the caller masks it.
#[derive(Debug, Clone)]
pub struct DrilldownItem {
    pub application_id: Uuid,
    pub business_unit_id: Uuid,
    pub job_id: Uuid,
    pub job_title: String,
    pub candidate_id: Uuid,
    pub full_name: Option<String>,
    pub anonymized: bool,
    pub stage_id: Uuid,
    pub stage_name: Option<String>,
    pub stage_default_key: Option<String>,
    pub stage_category: String,
    pub source: String,
    pub created_at: Timestamp,
    pub event_at: Timestamp,
}

/// A page and the number of applications behind the bar.
#[derive(Debug, Clone)]
pub struct DrilldownPage {
    pub total: i64,
    pub items: Vec<DrilldownItem>,
    pub next_cursor: Option<String>,
}

/// Which applications of the cohort a bar counts.
#[derive(Debug, Default)]
struct Selection {
    job: Option<Uuid>,
    min_rank: Option<i32>,
    below_rank: Option<i32>,
    min_position: Option<String>,
    below_position: Option<String>,
    hired: bool,
    not_hired: bool,
    source: Option<String>,
    /// The bar counts the hire, so the list is ordered by hire time.
    at_hire: bool,
}

/// The reach of one funnel bar: what the cohort must satisfy to count in it.
enum Threshold {
    Rank(i32),
    Position(String),
    Hired,
}

impl Selection {
    fn require(&mut self, threshold: Threshold) {
        match threshold {
            Threshold::Rank(rank) => self.min_rank = Some(rank),
            Threshold::Position(position) => self.min_position = Some(position),
            Threshold::Hired => self.hired = true,
        }
    }

    fn exclude(&mut self, threshold: Threshold) {
        match threshold {
            Threshold::Rank(rank) => self.below_rank = Some(rank),
            Threshold::Position(position) => self.below_position = Some(position),
            Threshold::Hired => self.not_hired = true,
        }
    }
}

/// The selection of a funnel bar from the thresholds of the funnel's bars.
fn funnel_selection(
    mut thresholds: impl Iterator<Item = (String, Threshold)>,
    bar: &str,
    measure: Measure,
    job: Option<Uuid>,
) -> Result<Selection, AnalyticsError> {
    let (_, own) = thresholds
        .find(|(key, _)| key == bar)
        .ok_or(AnalyticsError::NotDrillable)?;
    let next = thresholds.next().map(|(_, threshold)| threshold);
    let mut selection = Selection {
        job,
        ..Selection::default()
    };
    match (measure, next) {
        (Measure::Reached, _) => {
            selection.at_hire = matches!(own, Threshold::Hired);
            selection.require(own);
        }
        (Measure::MovedOn, Some(next)) => {
            selection.require(own);
            selection.require(next);
        }
        (Measure::DidNotMoveOn, Some(next)) => {
            selection.require(own);
            selection.exclude(next);
        }
        _ => return Err(AnalyticsError::NotDrillable),
    }
    Ok(selection)
}

async fn selection(
    snapshot: &mut AnalyticsSnapshot,
    scope: &Scope,
    request: &DrilldownRequest,
) -> Result<Selection, AnalyticsError> {
    let dashboard = request.filters.dashboard;
    let bar = request.bar.as_str();
    match (dashboard, request.widget.as_str()) {
        (Dashboard::Executive | Dashboard::JobsFunnel, "funnel") => {
            let measure = request.measure.unwrap_or(Measure::Reached);
            match request.filters.job {
                Some(job) if dashboard == Dashboard::JobsFunnel => {
                    let bars = job_bars(snapshot, scope, job).await?;
                    funnel_selection(
                        bars.into_iter().map(|b| {
                            let threshold = if b.hired {
                                Threshold::Hired
                            } else {
                                Threshold::Position(b.position)
                            };
                            (b.bar.key, threshold)
                        }),
                        bar,
                        measure,
                        Some(job.as_uuid()),
                    )
                }
                _ => funnel_selection(
                    ORGANIZATION_BARS
                        .into_iter()
                        .zip(1..)
                        .map(|(key, rank)| (key.to_owned(), Threshold::Rank(rank))),
                    bar,
                    measure,
                    None,
                )
                .map(|mut selection| {
                    selection.at_hire = bar == "hired";
                    selection
                }),
            }
        }
        (Dashboard::JobsFunnel, "jobs") => {
            let job = Uuid::parse_str(bar).map_err(|_| AnalyticsError::NotDrillable)?;
            let mut selection = Selection {
                job: Some(job),
                ..Selection::default()
            };
            match request.measure {
                Some(Measure::Applications) => {}
                Some(Measure::Hires) => {
                    selection.hired = true;
                    selection.at_hire = true;
                }
                _ => return Err(AnalyticsError::NotDrillable),
            }
            Ok(selection)
        }
        (Dashboard::Sourcing, widget @ ("sources" | "hires_by_source")) => {
            if !SOURCES.contains(&bar) {
                return Err(AnalyticsError::NotDrillable);
            }
            let mut selection = Selection {
                source: Some(bar.to_owned()),
                ..Selection::default()
            };
            let measure = match (widget, request.measure) {
                ("hires_by_source", None) => Some(Measure::Hires),
                (_, measure) => measure,
            };
            match measure {
                Some(Measure::Hires) => {
                    selection.hired = true;
                    selection.at_hire = true;
                }
                Some(Measure::Applications) if widget == "sources" => {}
                Some(Measure::ReachedInterview) if widget == "sources" => {
                    selection.min_rank = Some(3);
                }
                _ => return Err(AnalyticsError::NotDrillable),
            }
            Ok(selection)
        }
        _ => Err(AnalyticsError::NotDrillable),
    }
}

pub(super) const PAGE: &str = concat!(
    cohort!(),
    r#", bar AS MATERIALIZED (
    SELECT p.application_id, p.business_unit_id, p.job_id, p.created_at,
           CASE WHEN $14 THEN p.hired_at ELSE p.created_at END AS event_at
    FROM progress p
    LEFT JOIN applications a ON $13::text IS NOT NULL AND a.organization_id = $1
        AND a.business_unit_id = p.business_unit_id AND a.job_id = p.job_id
        AND a.id = p.application_id
    WHERE ($7::int IS NULL OR p.rank >= $7)
      AND ($8::int IS NULL OR coalesce(p.rank, 0) < $8)
      AND ($9::text IS NULL OR p.hired_at IS NOT NULL OR p.furthest >= $9 COLLATE "C")
      AND ($10::text IS NULL OR (p.hired_at IS NULL AND coalesce(p.furthest < $10 COLLATE "C", true)))
      AND (NOT $11 OR p.hired_at IS NOT NULL)
      AND (NOT $12 OR p.hired_at IS NULL)
      AND ($13::text IS NULL OR a.source = $13)
)
SELECT (SELECT count(*) FROM bar) AS total, page.*
FROM (SELECT) AS one
LEFT JOIN LATERAL (
    SELECT b.application_id, b.business_unit_id, b.job_id, j.title, a.candidate_id, c.full_name,
           c.anonymized_at IS NOT NULL AS anonymized, s.id AS stage_id, s.name AS stage_name,
           s.default_key, s.category, a.source,
           (extract(epoch FROM b.created_at) * 1000000)::bigint AS created_micros,
           (extract(epoch FROM b.event_at) * 1000000)::bigint AS event_micros
    FROM (
        SELECT * FROM bar
        WHERE $15::text IS NULL OR (event_at, application_id) > ($15::text::timestamptz, $16::uuid)
        ORDER BY event_at, application_id
        LIMIT $17
    ) b
    CROSS JOIN LATERAL (
        SELECT source, candidate_id, current_stage_id FROM applications
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = b.business_unit_id
          AND job_id = b.job_id AND id = b.application_id
        LIMIT 1
    ) a
    JOIN jobs j ON j.organization_id = $1 AND j.business_unit_id = b.business_unit_id AND j.id = b.job_id
    JOIN candidates c ON c.organization_id = $1 AND c.business_unit_id = b.business_unit_id
        AND c.id = a.candidate_id
    JOIN pipeline_stages s ON s.organization_id = $1 AND s.business_unit_id = b.business_unit_id
        AND s.job_id = b.job_id AND s.id = a.current_stage_id
) page ON true
ORDER BY page.event_micros, page.application_id"#
);

#[derive(sqlx::FromRow)]
struct Row {
    total: i64,
    application_id: Option<Uuid>,
    business_unit_id: Option<Uuid>,
    job_id: Option<Uuid>,
    title: Option<String>,
    candidate_id: Option<Uuid>,
    full_name: Option<String>,
    anonymized: Option<bool>,
    stage_id: Option<Uuid>,
    stage_name: Option<String>,
    default_key: Option<String>,
    category: Option<String>,
    source: Option<String>,
    created_micros: Option<i64>,
    event_micros: Option<i64>,
}

fn item(row: Row) -> Option<Result<DrilldownItem, sqlx::Error>> {
    let application_id = row.application_id?;
    let time = |micros: Option<i64>| {
        micros
            .and_then(|micros| Timestamp::from_microsecond(micros).ok())
            .ok_or_else(|| sqlx::Error::Decode("invalid drill-down time".into()))
    };
    Some((|| {
        let missing = || sqlx::Error::Decode("incomplete drill-down row".into());
        Ok(DrilldownItem {
            application_id,
            business_unit_id: row.business_unit_id.ok_or_else(missing)?,
            job_id: row.job_id.ok_or_else(missing)?,
            job_title: row.title.ok_or_else(missing)?,
            candidate_id: row.candidate_id.ok_or_else(missing)?,
            full_name: row.full_name,
            anonymized: row.anonymized.ok_or_else(missing)?,
            stage_id: row.stage_id.ok_or_else(missing)?,
            stage_name: row.stage_name,
            stage_default_key: row.default_key,
            stage_category: row.category.ok_or_else(missing)?,
            source: row.source.ok_or_else(missing)?,
            created_at: time(row.created_micros)?,
            event_at: time(row.event_micros)?,
        })
    })())
}

/// The list behind a bar. `total` is the number on the bar for the same filters and snapshot.
pub async fn drilldown(
    snapshot: &mut AnalyticsSnapshot,
    request: &DrilldownRequest,
) -> Result<DrilldownPage, AnalyticsError> {
    let scope = Scope::new(snapshot, &request.filters.units, request.filters.period);
    let selection = selection(snapshot, &scope, request).await?;
    let limit = usize::from(request.limit);
    let rows: Vec<Row> = scope
        .bind(sqlx::query_as(PAGE))
        .bind(selection.job)
        .bind(selection.min_rank)
        .bind(selection.below_rank)
        .bind(selection.min_position)
        .bind(selection.below_position)
        .bind(selection.hired)
        .bind(selection.not_hired)
        .bind(selection.source)
        .bind(selection.at_hire)
        .bind(request.cursor.map(|cursor| cursor.entered_at.to_string()))
        .bind(request.cursor.map(|cursor| cursor.application))
        .bind(i64::from(request.limit) + 1)
        .fetch_all(snapshot.statement("drilldown"))
        .await?;
    let total = rows.first().map_or(0, |row| row.total);
    let mut items = rows
        .into_iter()
        .filter_map(item)
        .collect::<Result<Vec<_>, _>>()?;
    let more = items.len() > limit;
    items.truncate(limit);
    let next_cursor = items
        .last()
        .filter(|_| more)
        .map(|item| encode_cursor(item.event_at.as_microsecond(), item.application_id));
    Ok(DrilldownPage {
        total,
        items,
        next_cursor,
    })
}
