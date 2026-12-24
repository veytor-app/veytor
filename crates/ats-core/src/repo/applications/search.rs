//! The board's search and filter reads (spec `pipeline-and-scorecards` §7.11, ADR 0008 §6).
//!
//! Each statement is the unfiltered board or column statement with the same predicate added to
//! the page, the count and the matched count. Every parameter is optional in SQL, so the planner
//! sees constants: these statements run unnamed (`persistent(false)`), which plans them with the
//! actual parameter values and never reuses a generic plan that cannot see the term.
//!
//! The search term is folded, checked for a usable trigram, and escaped by SQL functions only;
//! Rust never folds. The candidates that match come from one `SECURITY DEFINER` function
//! (`talvoro_search_candidates`, ADR 0003 section 7), because under row-level security PostgreSQL
//! cannot push the trigram match into `candidates_search_idx`. It is called once per statement,
//! in a materialized CTE, and returns candidate IDs only.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{BoardColumn, Card, Cursor};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, JobId};
use crate::repo::{micros, tenant_sql};
use crate::tenancy::TenantTx;

/// The text of each [`ScorecardStatus`], shared by the query parameter and the statements.
macro_rules! scorecard_status {
    (pending) => {
        "pending"
    };
    (complete) => {
        "complete"
    };
    (none) => {
        "none"
    };
}

// The scorecard status of an application over its counters, every stage included (§5.2).
// `Pending`: at least one `requested` row. `Complete`: none requested and at least one
// `submitted`. `None`: no scorecard row. Plain comments keep the published schema unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = PipelineScorecardFilter)]
pub enum ScorecardStatus {
    Pending,
    Complete,
    None,
}

impl ScorecardStatus {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Pending => scorecard_status!(pending),
            Self::Complete => scorecard_status!(complete),
            Self::None => scorecard_status!(none),
        }
    }
}

/// The parameters of §7.11, combined with `AND`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchFilters {
    /// The term as the client sent it. SQL folds, checks, and escapes it.
    pub q: Option<String>,
    /// `stage_entered_at` at or after this time.
    pub entered_after: Option<Timestamp>,
    /// `stage_entered_at` before this time.
    pub entered_before: Option<Timestamp>,
    pub scorecards: Option<ScorecardStatus>,
}

impl SearchFilters {
    /// True when no parameter is present: the unfiltered statements apply.
    pub fn is_empty(&self) -> bool {
        self.q.is_none()
            && self.entered_after.is_none()
            && self.entered_before.is_none()
            && self.scorecards.is_none()
    }
}

/// The answer of a filtered read.
#[derive(Debug)]
pub enum Searched<T> {
    /// The term holds no run of three letters or digits after folding. Nothing was scanned.
    TermTooShort,
    Found(T),
}

macro_rules! micros_to_timestamp {
    ($param:literal) => {
        concat!(
            "(TIMESTAMP '1970-01-01' + (",
            $param,
            "::bigint / 86400000000)::integer * INTERVAL '1 day' + (",
            $param,
            "::bigint % 86400000000) * INTERVAL '1 microsecond') AT TIME ZONE 'UTC'"
        )
    };
}

/// True when the term holds a run of at least 3 letters or digits after folding. Decided in SQL
/// (the search function decides it again before it scans), and a constant once the parameter is
/// known.
macro_rules! term_is_usable {
    ($q:literal) => {
        concat!(
            "(public.talvoro_search_fold(",
            $q,
            "::text) ~ '[[:alnum:]]{3}')"
        )
    };
}

/// The candidates of the unit that match the term, computed once per statement.
macro_rules! hits_cte {
    ($q:literal) => {
        concat!(
            "hits AS MATERIALIZED (
         SELECT h AS id FROM public.talvoro_search_candidates($1, $2, ",
            $q,
            "::text) AS h
     )"
        )
    };
}

/// Time in stage and scorecard status on the applications aliased `$a`.
macro_rules! filter_sql {
    ($a:literal, $after:literal, $before:literal, $cards:literal) => {
        concat!(
            "AND (",
            $after,
            "::bigint IS NULL OR ",
            $a,
            ".stage_entered_at >= ",
            micros_to_timestamp!($after),
            ")
             AND (",
            $before,
            "::bigint IS NULL OR ",
            $a,
            ".stage_entered_at < ",
            micros_to_timestamp!($before),
            ")
             AND (",
            $cards,
            "::text IS NULL
                  OR (",
            $cards,
            " = '",
            scorecard_status!(pending),
            "' AND ",
            $a,
            ".scorecards_requested > 0)
                  OR (",
            $cards,
            " = '",
            scorecard_status!(complete),
            "' AND ",
            $a,
            ".scorecards_requested = 0 AND ",
            $a,
            ".scorecards_submitted > 0)
                  OR (",
            $cards,
            " = '",
            scorecard_status!(none),
            "' AND ",
            $a,
            ".scorecards_requested = 0 AND ",
            $a,
            ".scorecards_submitted = 0))"
        )
    };
}

/// The same, and the candidate is one of the `hits`.
macro_rules! search_filter_sql {
    ($a:literal, $after:literal, $before:literal, $cards:literal) => {
        concat!(
            filter_sql!($a, $after, $before, $cards),
            "
             AND ",
            $a,
            ".candidate_id = ANY (ARRAY(SELECT id FROM hits))"
        )
    };
}

/// The columns of a card that come from `applications`, under the alias `ap`.
macro_rules! application_columns {
    () => {
        "ap.id, ap.organization_id, ap.business_unit_id, ap.job_id, ap.candidate_id,
                        ap.current_stage_id, ap.automations_held, ap.revision, ap.stage_entered_at, ap.created_at,
                        ap.scorecards_requested, ap.scorecards_submitted"
    };
}

/// With a search term the matches are joined to the job's applications once. The matched counts
/// and the page of every stage are then read from that one set.
macro_rules! found_cte {
    () => {
        concat!(
            ",
     found AS MATERIALIZED (
         SELECT ap.id, ap.current_stage_id, ap.stage_entered_at
         FROM applications ap
         WHERE /*tenant*/ap.organization_id = $1 AND ap.business_unit_id = $2 AND ap.job_id = $3
           ",
            search_filter_sql!("ap", "$5", "$6", "$7"),
            "
     ),
     matched AS (
         SELECT current_stage_id, count(*) AS matched_count FROM found GROUP BY current_stage_id
     )"
        )
    };
}

/// The applications a stage's page is read from, without a search term.
macro_rules! page_of_applications {
    () => {
        concat!(
            "FROM applications ap
                 WHERE /*tenant*/ap.organization_id = $1 AND ap.business_unit_id = $2 AND ap.job_id = $3
                   AND ap.current_stage_id = s.id
                   ",
            filter_sql!("ap", "$5", "$6", "$7")
        )
    };
}

/// One count per stage, each a range of the board index (or of a partial index) with the stage
/// as an equality, so time bounds and scorecard statuses are index conditions.
macro_rules! matched_per_stage {
    () => {
        concat!(
            "LEFT JOIN LATERAL (
         SELECT count(*) AS matched_count
         FROM applications ap
         WHERE /*tenant*/ap.organization_id = $1 AND ap.business_unit_id = $2 AND ap.job_id = $3
           AND ap.current_stage_id = s.id
           ",
            filter_sql!("ap", "$5", "$6", "$7"),
            "
     ) matched ON true"
        )
    };
}

/// The matched count of `scorecards=none` without time bounds: the stage total minus the rows
/// with a scorecard, which the two partial indexes hold. No statement reads the unscored rows.
macro_rules! matched_unscored {
    () => {
        "LEFT JOIN LATERAL (
         SELECT coalesce(counts.application_count, 0)
              - (SELECT count(*) FROM applications ap
                 WHERE /*tenant*/ap.organization_id = $1 AND ap.business_unit_id = $2 AND ap.job_id = $3
                   AND ap.current_stage_id = s.id AND ap.scorecards_requested > 0)
              - (SELECT count(*) FROM applications ap
                 WHERE /*tenant*/ap.organization_id = $1 AND ap.business_unit_id = $2 AND ap.job_id = $3
                   AND ap.current_stage_id = s.id AND ap.scorecards_submitted > 0
                   AND ap.scorecards_requested = 0) AS matched_count
     ) matched ON true"
    };
}

/// A board read. `$with` opens the statement (the hits, with a search term), `$matched_cte`
/// adds the grouped count, `$matched_join` joins the matched count, `$page` is the source of
/// the pages, `$usable` the term check. Parameters: the organization, unit and job, the page
/// limit, then time bounds and scorecard status, then the term when there is one.
macro_rules! board_filtered_sql {
    ($with:expr, $matched_cte:expr, $matched_join:expr, $page:expr, $usable:expr) => {
        concat!(
            "WITH ",
            $with,
            stage_counts_cte!(),
            $matched_cte,
            "
     SELECT j.id AS job_id, j.title, j.status,
            CASE WHEN s.id IS NOT NULL THEN jsonb_build_object(
                'id', s.id, 'job_id', s.job_id, 'category', s.category, 'default_key', s.default_key,
                'name', s.name, 'position', s.position, 'entry_automations_json', s.entry_automations_json,
                'archived_at', NULL,
                'created_at', (extract(epoch FROM s.created_at) * 1000000)::bigint,
                'updated_at', (extract(epoch FROM s.updated_at) * 1000000)::bigint
            ) END AS stage,
            coalesce(counts.application_count, 0) AS application_count,
            coalesce(matched.matched_count, 0) AS matched_count,
            ",
            $usable,
            " AS term_usable,
            coalesce(page.cards, '[]'::jsonb) AS cards
     FROM jobs j
     LEFT JOIN pipeline_stages s ON (s.organization_id, s.business_unit_id, s.job_id) =
                                    (j.organization_id, j.business_unit_id, j.id)
                                AND s.archived_at IS NULL
     LEFT JOIN counts ON counts.stage_id = s.id
     ",
            $matched_join,
            "
     LEFT JOIN LATERAL (
         SELECT jsonb_agg(to_jsonb(card) ORDER BY card.stage_entered_at, card.id) AS cards
         FROM (
             SELECT ",
            card_columns!(),
            "
             FROM (
                 SELECT ",
            application_columns!(),
            "
                 ",
            $page,
            "
                 ORDER BY ap.stage_entered_at, ap.id LIMIT $4
             ) a
             JOIN candidates c ON (c.organization_id, c.business_unit_id, c.id) =
                                  (a.organization_id, a.business_unit_id, a.candidate_id)
         ) card
     ) page ON true
     WHERE /*tenant*/j.organization_id = $1 AND j.business_unit_id = $2 AND j.id = $3
     ORDER BY s.position, s.id"
        )
    };
}

/// A board with a search term: the term is `$8`.
const BOARD_SEARCHED: &str = board_filtered_sql!(
    concat!(hits_cte!("$8"), ",\n     "),
    found_cte!(),
    "LEFT JOIN matched ON matched.current_stage_id = s.id",
    "FROM (SELECT f.id FROM found f WHERE f.current_stage_id = s.id
                       ORDER BY f.stage_entered_at, f.id LIMIT $4) f
                 JOIN applications ap ON /*tenant*/ap.organization_id = $1 AND ap.business_unit_id = $2
                      AND ap.job_id = $3 AND ap.id = f.id",
    term_is_usable!("$8")
);
/// A board with time bounds or a scorecard status only: the matches are counted per stage.
const BOARD_FILTERED: &str = board_filtered_sql!(
    "",
    "",
    matched_per_stage!(),
    page_of_applications!(),
    "true"
);
/// A board with `scorecards=none` and no time bound.
pub(super) const BOARD_UNSCORED: &str =
    board_filtered_sql!("", "", matched_unscored!(), page_of_applications!(), "true");

/// A column read. Parameters: the organization, unit, job and stage, the page limit, the cursor
/// (microseconds and ID, or null), then time bounds and scorecard status, then the term when
/// there is one.
macro_rules! column_filtered_sql {
    ($with:expr, $filter:expr, $usable:expr) => {
        concat!(
            $with,
            "SELECT ",
            $usable,
            " AS term_usable,
            CASE WHEN card.id IS NOT NULL THEN to_jsonb(card) END AS card
     FROM pipeline_stages s
     LEFT JOIN LATERAL (
         SELECT ",
            card_columns!(),
            "
         FROM (
             SELECT ap.id, ap.organization_id, ap.business_unit_id, ap.job_id, ap.candidate_id,
                    ap.current_stage_id, ap.automations_held, ap.revision, ap.stage_entered_at, ap.created_at,
                    ap.scorecards_requested, ap.scorecards_submitted
             FROM applications ap
             WHERE /*tenant*/ap.organization_id = $1 AND ap.business_unit_id = $2 AND ap.job_id = $3
               AND ap.current_stage_id = $4
               AND ($6::bigint IS NULL OR (ap.stage_entered_at, ap.id) > (",
            micros_to_timestamp!("$6"),
            ", $7::uuid))
               ",
            $filter,
            "
             ORDER BY ap.stage_entered_at, ap.id LIMIT $5
         ) a
         JOIN candidates c ON (c.organization_id, c.business_unit_id, c.id) =
                              (a.organization_id, a.business_unit_id, a.candidate_id)
         ORDER BY a.stage_entered_at, a.id
     ) card ON true
     WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2
       AND s.job_id = $3 AND s.id = $4 AND s.archived_at IS NULL"
        )
    };
}

/// PROTOTYPE: a bounded walk in column order first, the whole hit set only when it falls short.
const COLUMN_SEARCHED: &str = concat!(
    "WITH near AS MATERIALIZED (
         SELECT w.* FROM (
             SELECT ap.id, ap.organization_id, ap.business_unit_id, ap.job_id, ap.candidate_id, ap.current_stage_id, ap.automations_held, ap.revision, ap.stage_entered_at, ap.created_at, ap.scorecards_requested, ap.scorecards_submitted FROM applications ap
             WHERE /*tenant*/ap.organization_id = $1 AND ap.business_unit_id = $2 AND ap.job_id = $3
               AND ap.current_stage_id = $4
               AND ($6::bigint IS NULL OR (ap.stage_entered_at, ap.id) > (",
    micros_to_timestamp!("$6"), ", $7::uuid))
               ", filter_sql!("ap", "$8", "$9", "$10"), "
             ORDER BY ap.stage_entered_at, ap.id LIMIT 2000
         ) w
         CROSS JOIN LATERAL (
             SELECT 1 FROM candidates c
             WHERE /*tenant*/c.organization_id = $1 AND c.business_unit_id = $2 AND c.id = w.candidate_id
               AND strpos(c.search_key, public.talvoro_search_fold($11::text)) > 0
             OFFSET 0
         ) m
         ORDER BY w.stage_entered_at, w.id LIMIT $5
     ), hits AS MATERIALIZED (
         SELECT h AS id FROM public.talvoro_search_candidates($1, $2, $11::text) AS h
         WHERE (SELECT count(*) FROM near) < $5
     ), rows AS (
         SELECT * FROM near WHERE (SELECT count(*) FROM near) >= $5
         UNION ALL
         SELECT * FROM (
             SELECT ap.id, ap.organization_id, ap.business_unit_id, ap.job_id, ap.candidate_id, ap.current_stage_id, ap.automations_held, ap.revision, ap.stage_entered_at, ap.created_at, ap.scorecards_requested, ap.scorecards_submitted FROM applications ap
             WHERE /*tenant*/ap.organization_id = $1 AND ap.business_unit_id = $2 AND ap.job_id = $3
               AND ap.current_stage_id = $4
               AND ($6::bigint IS NULL OR (ap.stage_entered_at, ap.id) > (",
    micros_to_timestamp!("$6"), ", $7::uuid))
               ", filter_sql!("ap", "$8", "$9", "$10"), "
               AND (SELECT count(*) FROM near) < $5
               AND ap.candidate_id IN (SELECT id FROM hits)
             ORDER BY ap.stage_entered_at, ap.id LIMIT $5
         ) f
     )
     SELECT ", term_is_usable!("$11"), " AS term_usable,
            CASE WHEN card.id IS NOT NULL THEN to_jsonb(card) END AS card
     FROM pipeline_stages s
     LEFT JOIN LATERAL (
         SELECT ", card_columns!(), "
         FROM rows a
         JOIN candidates c ON (c.organization_id, c.business_unit_id, c.id) =
                              (a.organization_id, a.business_unit_id, a.candidate_id)
         ORDER BY a.stage_entered_at, a.id
     ) card ON true
     WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2
       AND s.job_id = $3 AND s.id = $4 AND s.archived_at IS NULL"
);
/// A column with time bounds or a scorecard status only.
const COLUMN_FILTERED: &str =
    column_filtered_sql!("", filter_sql!("ap", "$8", "$9", "$10"), "true");

/// The statement that answers a board read under `filters`.
pub(super) fn board_statement(filters: &SearchFilters) -> &'static str {
    if filters.q.is_some() {
        BOARD_SEARCHED
    } else if filters.scorecards == Some(ScorecardStatus::None)
        && filters.entered_after.is_none()
        && filters.entered_before.is_none()
    {
        BOARD_UNSCORED
    } else {
        BOARD_FILTERED
    }
}

/// The statements the plan tests explain. A board takes the organization, unit and job, the page
/// limit, the time bounds in microseconds, the scorecard status, and, when searched, the term.
pub const BOARD_FILTERED_SQL: &str = BOARD_FILTERED;
pub const BOARD_SEARCHED_SQL: &str = BOARD_SEARCHED;
/// A column takes the organization, unit, job and stage, the page limit, the cursor microseconds
/// and ID, the time bounds in microseconds, the scorecard status, and, when searched, the term.
pub const COLUMN_FILTERED_SQL: &str = COLUMN_FILTERED;
pub const COLUMN_SEARCHED_SQL: &str = COLUMN_SEARCHED;

/// One statement: the stages, their exact counts, their matched counts, and a bounded page of
/// each stage's matches. An empty vector is a missing job.
pub async fn board_filtered(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    limit: u16,
    filters: &SearchFilters,
) -> Result<Searched<Vec<BoardColumn>>, DbError> {
    let sql = tenant_sql(board_statement(filters));
    let query = sqlx::query_as(&sql)
        .persistent(false)
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(i64::from(limit))
        .bind(filters.entered_after.map(micros))
        .bind(filters.entered_before.map(micros))
        .bind(filters.scorecards.map(ScorecardStatus::as_str));
    let query = match filters.q.as_deref() {
        Some(term) => query.bind(term),
        None => query,
    };
    let rows: Vec<BoardColumn> = query.fetch_all(tx.conn()).await?;
    if rows
        .first()
        .is_some_and(|row| row.term_usable == Some(false))
    {
        return Ok(Searched::TermTooShort);
    }
    Ok(Searched::Found(rows))
}

/// One statement: a keyset page of the stage's matches. `None` is a missing or archived stage.
pub async fn column_page_filtered(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    stage: Uuid,
    after: Option<Cursor>,
    limit: u16,
    filters: &SearchFilters,
) -> Result<Searched<Option<Vec<Card>>>, DbError> {
    let sql = tenant_sql(if filters.q.is_some() {
        COLUMN_SEARCHED
    } else {
        COLUMN_FILTERED
    });
    let query = sqlx::query_as(&sql)
        .persistent(false)
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(stage)
        .bind(i64::from(limit))
        .bind(after.as_ref().map(|cursor| micros(cursor.entered_at)))
        .bind(after.as_ref().map(|cursor| cursor.application))
        .bind(filters.entered_after.map(micros))
        .bind(filters.entered_before.map(micros))
        .bind(filters.scorecards.map(ScorecardStatus::as_str));
    let query = match filters.q.as_deref() {
        Some(term) => query.bind(term),
        None => query,
    };
    let rows: Vec<(bool, Option<sqlx::types::Json<Card>>)> = query.fetch_all(tx.conn()).await?;
    if rows.first().is_some_and(|(usable, _)| !usable) {
        return Ok(Searched::TermTooShort);
    }
    if rows.is_empty() {
        return Ok(Searched::Found(None));
    }
    let mut cards: Vec<_> = rows
        .into_iter()
        .filter_map(|(_, card)| card.map(|card| card.0))
        .collect();
    cards.sort_unstable_by_key(|card| (card.stage_entered_at, card.id));
    Ok(Searched::Found(Some(cards)))
}

#[cfg(test)]
mod scorecard_status_tests {
    use serde::de::{IntoDeserializer, value};

    use super::*;

    #[test]
    fn the_parameter_text_and_the_statement_text_are_the_same() {
        for status in [
            ScorecardStatus::Pending,
            ScorecardStatus::Complete,
            ScorecardStatus::None,
        ] {
            let text: value::StrDeserializer<'_, value::Error> =
                status.as_str().into_deserializer();
            assert_eq!(ScorecardStatus::deserialize(text), Ok(status));
        }
    }
}
