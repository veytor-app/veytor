//! The applications behind a bar (spec §7.9): the bar's own set, paged by
//! `(event_at, application_id)`.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::Timestamp;
use jiff::civil::date;
use sqlx::postgres::PgRow;
use sqlx::{FromRow, Row as _};
use uuid::Uuid;

use super::dashboards::{ORGANIZATION_BARS, Query, Scope, UNKNOWN_BOARD};
use super::offers::{OFFER_BARS, OFFER_COLUMNS, offer_cohort};
use super::period::midnight;
use super::sql::stages;
use super::{AnalyticsError, AnalyticsSnapshot, Dashboard, DashboardRequest};
use crate::ids::JobId;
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
    /// The offer the offer funnel counts: an application can have more than one.
    pub offer_id: Option<Uuid>,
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
pub(super) struct Selection {
    pub(super) job: Option<Uuid>,
    pub(super) min_rank: Option<i32>,
    pub(super) below_rank: Option<i32>,
    pub(super) min_position: Option<String>,
    pub(super) below_position: Option<String>,
    pub(super) hired: bool,
    pub(super) not_hired: bool,
    pub(super) source: Option<String>,
    /// A job board of the `job_board` source; `Some(None)` is the applications without one.
    pub(super) board: Option<Option<String>>,
    /// The bar counts the hire, so the list is ordered by hire time.
    pub(super) at_hire: bool,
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

/// The stages that are the bars of a job's funnel, in its order: what a drill-down needs of
/// them, without counting the bars. No row when the job is not one of the units'.
pub(super) const JOB_STAGES: &str = "
SELECT s.id, s.default_key, s.position, s.category
FROM jobs j
LEFT JOIN pipeline_stages s ON s.organization_id = $1 AND s.business_unit_id = j.business_unit_id
    AND s.job_id = j.id
    AND (s.category = 'hired' OR (s.category = 'active' AND s.archived_at IS NULL))
WHERE /*tenant*/j.organization_id = $1 AND j.business_unit_id = ANY($2) AND j.id = $3
ORDER BY s.category = 'hired', s.position";

/// The key and the threshold of each bar of a job's funnel.
async fn job_thresholds(
    snapshot: &mut AnalyticsSnapshot,
    scope: &Scope,
    job: JobId,
) -> Result<Vec<(String, Threshold)>, AnalyticsError> {
    type Stage = (Option<Uuid>, Option<String>, Option<String>, Option<String>);
    let rows: Vec<Stage> = sqlx::query_as(JOB_STAGES)
        .bind(scope.organization())
        .bind(scope.units())
        .bind(job.as_uuid())
        .fetch_all(snapshot.statement("drilldown"))
        .await?;
    if rows.is_empty() {
        return Err(AnalyticsError::NotFound);
    }
    Ok(rows
        .into_iter()
        // A job without stages has one row of nulls.
        .filter_map(|(id, default_key, position, category)| {
            let (id, position, category) = (id?, position?, category?);
            let threshold = if category == "hired" {
                Threshold::Hired
            } else {
                Threshold::Position(position)
            };
            Some((default_key.unwrap_or_else(|| id.to_string()), threshold))
        })
        .collect())
}

/// The measures of a funnel bar.
fn funnel_measure(measure: Option<Measure>) -> Result<Measure, AnalyticsError> {
    match measure.unwrap_or(Measure::Reached) {
        measure @ (Measure::Reached | Measure::MovedOn | Measure::DidNotMoveOn) => Ok(measure),
        _ => Err(AnalyticsError::NotDrillable),
    }
}

/// The selection that the fixed sets decide alone. `None` for the funnel of one job, whose bars
/// are that job's stages and need the database.
fn fixed_selection(
    dashboard: Dashboard,
    widget: &str,
    bar: &str,
    measure: Option<Measure>,
    job: Option<JobId>,
) -> Result<Option<Selection>, AnalyticsError> {
    match (dashboard, widget) {
        (Dashboard::Executive | Dashboard::JobsFunnel, "funnel") => {
            let measure = funnel_measure(measure)?;
            if dashboard == Dashboard::JobsFunnel && job.is_some() {
                return Ok(None);
            }
            let mut selection = funnel_selection(
                ORGANIZATION_BARS
                    .into_iter()
                    .zip(1..)
                    .map(|(key, rank)| (key.to_owned(), Threshold::Rank(rank))),
                bar,
                measure,
                None,
            )?;
            selection.at_hire = bar == "hired";
            Ok(Some(selection))
        }
        (Dashboard::JobsFunnel, "jobs") => {
            let job = Uuid::parse_str(bar).map_err(|_| AnalyticsError::NotDrillable)?;
            let mut selection = Selection {
                job: Some(job),
                ..Selection::default()
            };
            match measure {
                Some(Measure::Applications) => {}
                Some(Measure::Hires) => {
                    selection.hired = true;
                    selection.at_hire = true;
                }
                _ => return Err(AnalyticsError::NotDrillable),
            }
            Ok(Some(selection))
        }
        (Dashboard::Sourcing, widget @ ("sources" | "hires_by_source")) => {
            if !SOURCES.contains(&bar) {
                return Err(AnalyticsError::NotDrillable);
            }
            let mut selection = Selection {
                source: Some(bar.to_owned()),
                ..Selection::default()
            };
            let measure = match (widget, measure) {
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
            Ok(Some(selection))
        }
        (Dashboard::Sourcing, "job_boards") => {
            let board = (bar != UNKNOWN_BOARD).then(|| bar.to_owned());
            if board.as_deref().is_some_and(|board| !is_board(board)) {
                return Err(AnalyticsError::NotDrillable);
            }
            let mut selection = Selection {
                source: Some("job_board".to_owned()),
                board: Some(board),
                ..Selection::default()
            };
            match measure {
                Some(Measure::Applications) => {}
                Some(Measure::ReachedInterview) => selection.min_rank = Some(3),
                Some(Measure::Hires) => {
                    selection.hired = true;
                    selection.at_hire = true;
                }
                _ => return Err(AnalyticsError::NotDrillable),
            }
            Ok(Some(selection))
        }
        _ => Err(AnalyticsError::NotDrillable),
    }
}

/// The shape `applications.source_detail` has.
fn is_board(text: &str) -> bool {
    (1..=40).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// The column of the offer cohort that a bar and measure of the offer funnel require, and the
/// one they exclude.
fn offer_selection(bar: &str, measure: Option<Measure>) -> Result<OfferSelection, AnalyticsError> {
    let index = OFFER_BARS
        .iter()
        .position(|key| *key == bar)
        .ok_or(AnalyticsError::NotDrillable)?;
    let next = OFFER_COLUMNS.get(index + 1).copied();
    let column = OFFER_COLUMNS[index];
    let filter = match (funnel_measure(measure)?, next) {
        (Measure::Reached, _) => format!("{column} IS NOT NULL"),
        (Measure::MovedOn, Some(next)) => {
            format!("{column} IS NOT NULL AND {next} IS NOT NULL")
        }
        (Measure::DidNotMoveOn, Some(next)) => {
            format!("{column} IS NOT NULL AND {next} IS NULL")
        }
        _ => return Err(AnalyticsError::NotDrillable),
    };
    Ok(OfferSelection { column, filter })
}

/// The offers of the cohort a bar counts, listed by the time of the bar.
#[derive(Debug)]
pub(super) struct OfferSelection {
    column: &'static str,
    filter: String,
}

/// Refuses, without the database, a widget that does not exist or a bar or measure that does not
/// fit it. What it accepts can still be refused by [`drilldown`], which reads a job's stages.
///
/// # Errors
///
/// [`AnalyticsError::NotDrillable`].
pub fn check_drilldown(
    dashboard: Dashboard,
    widget: &str,
    bar: &str,
    measure: Option<Measure>,
    job: Option<JobId>,
) -> Result<(), AnalyticsError> {
    if (dashboard, widget) == (Dashboard::Offers, "offer_funnel") {
        return offer_selection(bar, measure).map(drop);
    }
    fixed_selection(dashboard, widget, bar, measure, job).map(drop)
}

async fn selection(
    snapshot: &mut AnalyticsSnapshot,
    scope: &Scope,
    request: &DrilldownRequest,
) -> Result<Selection, AnalyticsError> {
    let (bar, measure, job) = (request.bar.as_str(), request.measure, request.filters.job);
    let fixed = fixed_selection(
        request.filters.dashboard,
        &request.widget,
        bar,
        measure,
        job,
    )?;
    match (fixed, job) {
        (Some(selection), _) => Ok(selection),
        (None, Some(job)) => funnel_selection(
            job_thresholds(snapshot, scope, job).await?.into_iter(),
            bar,
            funnel_measure(measure)?,
            Some(job.as_uuid()),
        ),
        // Only the funnel of one job is left to the database.
        (None, None) => Err(AnalyticsError::NotDrillable),
    }
}

/// A value of a drill-down statement after `$6`.
#[derive(Debug, Clone)]
pub(super) enum Value {
    Rank(i32),
    Text(String),
    Id(Uuid),
    Count(i64),
}

/// The statement of one drill-down, built from fixed fragments so that an unused filter is not in
/// it. It binds `$1` to `$6` as the cohort does, then `values` in order.
#[derive(Debug)]
pub(super) struct Statement {
    pub(super) sql: String,
    pub(super) values: Vec<Value>,
}

/// The transitions of the scope's applications into the stages `{predicate}` selects, since the
/// period began.
fn moves_into(predicate: &str) -> String {
    format!(
        "SELECT t.application_id FROM stages s
    CROSS JOIN LATERAL (
        SELECT application_id FROM stage_transitions
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = s.business_unit_id
          AND to_stage_id = s.id AND moved_at >= to_timestamp($3::float8 / 1000000)
          AND moved_at <= to_timestamp($5::float8 / 1000000)
        OFFSET 0
    ) t
    WHERE {predicate}"
    )
}

const HIRED: &str = "s.category = 'hired'";

/// The stages at or after a position of a job's board. A hired stage is after every position.
fn from_position(placeholder: &str) -> String {
    format!(
        r#"(s.category = 'hired' OR (s.category = 'active' AND s.position >= {placeholder} COLLATE "C"))"#
    )
}

/// The statement of a selection. The base set is the creation transitions of the period (ADR
/// 0021 A1: the cohort); "reached" is a semi-join on the transitions into a qualifying stage and
/// "below" an anti-join on the same set.
pub(super) fn statement(selection: &Selection, cursor: Option<Cursor>, limit: i64) -> Statement {
    let mut values = Vec::new();
    let bind = |values: &mut Vec<Value>, value: Value| {
        values.push(value);
        format!("${}", 6 + values.len())
    };

    // Every threshold a bar requires together with another is implied by the narrower one.
    // A list ordered by hire time is joined to the hires, which is its requirement, so nothing is
    // bound for it: every bound value is referenced by the statement.
    let required = if selection.hired || selection.at_hire {
        Some(HIRED.to_owned())
    } else if let Some(rank) = selection.min_rank {
        Some(format!(
            "s.rank >= {}",
            bind(&mut values, Value::Rank(rank))
        ))
    } else {
        selection
            .min_position
            .clone()
            .map(|position| from_position(&bind(&mut values, Value::Text(position))))
    };
    let excluded = if selection.not_hired {
        Some(HIRED.to_owned())
    } else if let Some(rank) = selection.below_rank {
        Some(format!(
            "s.rank >= {}",
            bind(&mut values, Value::Rank(rank))
        ))
    } else {
        selection
            .below_position
            .clone()
            .map(|position| from_position(&bind(&mut values, Value::Text(position))))
    };

    // The base set: one row for each creation transition of the period.
    let created = |filter: &str| {
        format!(
            "SELECT t.application_id, s.business_unit_id, s.job_id, s.id AS stage_id,
        t.moved_at AS created_at
    FROM stages s
    CROSS JOIN LATERAL (
        SELECT application_id, moved_at FROM stage_transitions
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = s.business_unit_id
          AND to_stage_id = s.id AND from_stage_id IS NULL
          AND moved_at >= to_timestamp($3::float8 / 1000000) AND moved_at < to_timestamp($4::float8 / 1000000)
          AND moved_at <= to_timestamp($5::float8 / 1000000)
        OFFSET 0
    ) t{filter}"
        )
    };

    let mut sql = format!("{})", stages!());
    // The hire time is needed only when the list is ordered by it, and then it is the filter.
    let event_at = if selection.at_hire {
        sql.push_str(&format!(
            ", matched AS (
    SELECT created_app.*, h.hired_at AS event_at
    FROM (
    {}
    ) created_app
    JOIN (
        SELECT t.application_id, min(t.moved_at) AS hired_at FROM stages s
        CROSS JOIN LATERAL (
            SELECT application_id, moved_at FROM stage_transitions
            WHERE /*tenant*/organization_id = $1 AND business_unit_id = s.business_unit_id
              AND to_stage_id = s.id AND moved_at >= to_timestamp($3::float8 / 1000000)
              AND moved_at <= to_timestamp($5::float8 / 1000000)
            OFFSET 0
        ) t
        WHERE {HIRED}
        GROUP BY t.application_id
    ) h ON h.application_id = created_app.application_id
)",
            created("")
        ));
        "m.event_at"
    } else {
        match &required {
            // An application created in a qualifying stage needs no lookup. Each branch reads
            // the creation transitions of its own stages only. A rejected stage has no rank, so
            // the second branch is `IS NOT TRUE`, not `NOT`.
            Some(predicate) => sql.push_str(&format!(
                ", matched AS (
    {}
    UNION ALL
    {}
      AND EXISTS (SELECT 1 FROM ({}) AS reached WHERE reached.application_id = t.application_id)
)",
                created(&format!("\n    WHERE {predicate}")),
                created(&format!("\n    WHERE ({predicate}) IS NOT TRUE")),
                moves_into(predicate)
            )),
            None => sql.push_str(&format!(", matched AS (\n    {}\n)", created(""))),
        }
        "m.created_at"
    };

    let source = selection.source.clone().map(|source| {
        let mut join = format!(
            "
    JOIN applications a ON a.organization_id = $1 AND a.business_unit_id = m.business_unit_id
        AND a.job_id = m.job_id AND a.id = m.application_id AND a.source = {}",
            bind(&mut values, Value::Text(source))
        );
        match selection.board.clone() {
            Some(Some(board)) => {
                join.push_str(" AND a.source_detail = ");
                join.push_str(&bind(&mut values, Value::Text(board)));
            }
            Some(None) => join.push_str(" AND a.source_detail IS NULL"),
            None => {}
        }
        join
    });
    sql.push_str(&format!(
        ", bar AS MATERIALIZED (
    SELECT m.application_id, m.business_unit_id, m.job_id, m.created_at, {event_at} AS event_at,
           m.application_id AS row_id, NULL::uuid AS offer_id
    FROM matched m{}",
        source.unwrap_or_default()
    ));
    if let Some(predicate) = excluded {
        sql.push_str(&format!(
            "
    WHERE NOT EXISTS (SELECT 1 FROM ({}) AS passed WHERE passed.application_id = m.application_id)",
            moves_into(&predicate)
        ));
    }
    sql.push_str("\n)");

    let (page, values) = paged(sql, values, cursor, limit);
    Statement { sql: page, values }
}

/// The statement of a bar of the offer funnel. It binds `$1` to `$5`, then `values`.
pub(super) fn offer_statement(
    selection: &OfferSelection,
    cursor: Option<Cursor>,
    limit: i64,
) -> Statement {
    // `$6` is the job of the other drill-downs; here it is bound and not used by the cohort.
    let sql = format!(
        "{}, bar AS MATERIALIZED (
    SELECT application_id, business_unit_id, job_id, NULL::timestamptz AS created_at,
           {} AS event_at, id AS row_id, id AS offer_id
    FROM cohort
    WHERE {} AND $6::uuid IS NULL
)",
        offer_cohort!(),
        selection.column,
        selection.filter
    );
    let (sql, values) = paged(sql, Vec::new(), cursor, limit);
    Statement { sql, values }
}

/// Completes a statement that ends with its `bar` entry: the total, and one page of it by
/// `(event_at, row_id)`.
fn paged(
    mut sql: String,
    mut values: Vec<Value>,
    cursor: Option<Cursor>,
    limit: i64,
) -> (String, Vec<Value>) {
    let bind = |values: &mut Vec<Value>, value: Value| {
        values.push(value);
        format!("${}", 6 + values.len())
    };
    // The cursor narrows the page only, so the total is the same on every page.
    let after = cursor
        .map(|cursor| {
            let time = bind(&mut values, Value::Text(cursor.entered_at.to_string()));
            let id = bind(&mut values, Value::Id(cursor.application));
            format!("WHERE (event_at, row_id) > ({time}::text::timestamptz, {id}::uuid)")
        })
        .unwrap_or_default();
    let limit = bind(&mut values, Value::Count(limit));
    // The total is joined to the page, so a page past the end is one row with no application.
    sql.push_str(&format!(
        ", page AS (
    SELECT * FROM bar
    {after}
    ORDER BY event_at, row_id
    LIMIT {limit}
)
SELECT n.total, x.*
FROM (SELECT count(*) AS total FROM bar) n
LEFT JOIN (
    SELECT b.application_id, b.row_id, b.offer_id, b.business_unit_id, b.job_id, j.title,
           a.candidate_id, c.full_name,
           c.anonymized_at IS NOT NULL AS anonymized, s.id AS stage_id, s.name AS stage_name,
           s.default_key, s.category, a.source,
           (extract(epoch FROM coalesce(b.created_at, a.created_at)) * 1000000)::bigint
               AS created_micros,
           (extract(epoch FROM b.event_at) * 1000000)::bigint AS event_micros
    FROM page b
    CROSS JOIN LATERAL (
        SELECT source, candidate_id, current_stage_id, created_at FROM applications
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = b.business_unit_id
          AND job_id = b.job_id AND id = b.application_id
        LIMIT 1
    ) a
    JOIN jobs j ON j.organization_id = $1 AND j.business_unit_id = b.business_unit_id
        AND j.id = b.job_id
    JOIN candidates c ON c.organization_id = $1 AND c.business_unit_id = b.business_unit_id
        AND c.id = a.candidate_id
    JOIN pipeline_stages s ON s.organization_id = $1 AND s.business_unit_id = b.business_unit_id
        AND s.job_id = b.job_id AND s.id = a.current_stage_id
) x ON true
ORDER BY x.event_micros, x.row_id"
    ));
    (sql, values)
}

/// A row of the statement: the total, with an application unless the page is empty.
struct Listed {
    total: i64,
    row: Option<Row>,
}

impl<'r> FromRow<'r, PgRow> for Listed {
    fn from_row(row: &'r PgRow) -> Result<Self, sqlx::Error> {
        let application: Option<Uuid> = row.try_get("application_id")?;
        Ok(Self {
            total: row.try_get("total")?,
            row: application.map(|_| Row::from_row(row)).transpose()?,
        })
    }
}

#[derive(sqlx::FromRow)]
struct Row {
    application_id: Uuid,
    offer_id: Option<Uuid>,
    business_unit_id: Uuid,
    job_id: Uuid,
    title: String,
    candidate_id: Uuid,
    full_name: Option<String>,
    anonymized: bool,
    stage_id: Uuid,
    stage_name: Option<String>,
    default_key: Option<String>,
    category: String,
    source: String,
    created_micros: i64,
    event_micros: i64,
}

fn item(row: Row) -> Result<DrilldownItem, sqlx::Error> {
    let time = |micros: i64| {
        Timestamp::from_microsecond(micros)
            .map_err(|_| sqlx::Error::Decode("invalid drill-down time".into()))
    };
    Ok(DrilldownItem {
        application_id: row.application_id,
        offer_id: row.offer_id,
        business_unit_id: row.business_unit_id,
        job_id: row.job_id,
        job_title: row.title,
        candidate_id: row.candidate_id,
        full_name: row.full_name,
        anonymized: row.anonymized,
        stage_id: row.stage_id,
        stage_name: row.stage_name,
        stage_default_key: row.default_key,
        stage_category: row.category,
        source: row.source,
        created_at: time(row.created_micros)?,
        event_at: time(row.event_micros)?,
    })
}

fn bind<'q, T>(mut query: Query<'q, T>, values: &[Value]) -> Query<'q, T> {
    for value in values {
        query = match value {
            Value::Rank(rank) => query.bind(*rank),
            Value::Text(text) => query.bind(text.clone()),
            Value::Id(id) => query.bind(*id),
            Value::Count(count) => query.bind(*count),
        };
    }
    query
}

/// The list behind a bar. `total` is the number on the bar for the same filters and snapshot.
pub async fn drilldown(
    snapshot: &mut AnalyticsSnapshot,
    request: &DrilldownRequest,
) -> Result<DrilldownPage, AnalyticsError> {
    let scope = Scope::new(snapshot, &request.filters.units, request.filters.period);
    let limit = usize::from(request.limit);
    let fetch = i64::from(request.limit) + 1;
    let (statement, job) = if (request.filters.dashboard, request.widget.as_str())
        == (Dashboard::Offers, "offer_funnel")
    {
        let selection = offer_selection(&request.bar, request.measure)?;
        (offer_statement(&selection, request.cursor, fetch), None)
    } else {
        let selection = selection(snapshot, &scope, request).await?;
        (statement(&selection, request.cursor, fetch), selection.job)
    };
    let query = scope.bind(sqlx::query_as(&statement.sql)).bind(job);
    let listed: Vec<Listed> = bind(query, &statement.values)
        .fetch_all(snapshot.statement("drilldown"))
        .await?;
    // The statement always returns the total.
    let total = listed.first().map_or(0, |listed| listed.total);
    let mut items = listed
        .into_iter()
        .filter_map(|listed| listed.row)
        .map(item)
        .collect::<Result<Vec<_>, _>>()?;
    let more = items.len() > limit;
    items.truncate(limit);
    let next_cursor = items.last().filter(|_| more).map(|item| {
        encode_cursor(
            item.event_at.as_microsecond(),
            item.offer_id.unwrap_or(item.application_id),
        )
    });
    Ok(DrilldownPage {
        total,
        items,
        next_cursor,
    })
}
