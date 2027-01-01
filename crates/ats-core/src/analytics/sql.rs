//! The SQL the dashboards and the drill-down share.
//!
//! Every statement binds `$1` organization, `$2` units, `$3` the period start, `$4` the instant
//! after the period, `$5` `as_of`, and, for the cohort and the fills, `$6` a job or `NULL`. No
//! statement reads the database clock (ADR 0021 A1).
//!
//! The instants are bound as integer microseconds and written `to_timestamp($n::float8 /
//! 1000000)`. That is immutable, so it is a constant of the plan; a text parameter cast to
//! `timestamptz` is converted again for every row.

/// The stages of the units (and of the job `$6`), each with the furthest default stage key at or
/// before it as a rank (`applied` 1 to `offer` 4, `hired` 5). Opens a `WITH` list and ends
/// inside the `stages` entry, before its closing parenthesis.
macro_rules! stages {
    () => {
        r"WITH stages AS MATERIALIZED (
    SELECT s.id, s.business_unit_id, s.job_id, s.category, s.default_key, s.name, s.position,
           s.archived_at IS NOT NULL AS archived,
           CASE s.category
               WHEN 'hired' THEN 5
               WHEN 'active' THEN coalesce((
                   SELECT array_position(ARRAY['applied', 'screening', 'interview', 'offer'], d.default_key)
                   FROM pipeline_stages d
                   WHERE d.organization_id = $1 AND d.business_unit_id = s.business_unit_id
                     AND d.job_id = s.job_id AND d.category = 'active'
                     AND d.default_key IS NOT NULL AND d.position <= s.position
                   ORDER BY (d.id = s.id) DESC, d.position DESC,
                            array_position(ARRAY['applied', 'screening', 'interview', 'offer'], d.default_key) DESC
                   LIMIT 1), 1)
           END AS rank
    FROM pipeline_stages s
    WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = ANY($2)
      AND ($6::uuid IS NULL OR s.job_id = $6)
"
    };
}

/// The `stages` and `moves` entries of a `WITH` list: every transition into a stage of the units
/// from the period start to `as_of`. Ends after the `moves` entry.
///
/// Transitions are read from the units' stages, one index range per stage.
macro_rules! moves {
    () => {
        concat!(
            crate::analytics::sql::stages!(),
            r"), moves AS (
    SELECT t.application_id, s.business_unit_id, s.job_id, s.category, s.position, s.rank,
           t.from_stage_id, t.moved_at
    FROM stages s
    CROSS JOIN LATERAL (
        SELECT application_id, from_stage_id, moved_at FROM stage_transitions
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = s.business_unit_id
          AND to_stage_id = s.id AND moved_at >= to_timestamp($3::float8 / 1000000)
          AND moved_at <= to_timestamp($5::float8 / 1000000)
        OFFSET 0
    ) t
)"
        )
    };
}

/// The `reached` entry of a `WITH` list after `stages`: the furthest rank of the applications that
/// got to rank 3 (interview) or above since the period began; join it with a `LEFT JOIN`.
macro_rules! reached {
    () => {
        r"reached AS (
    SELECT t.application_id, max(s.rank) AS rank
    FROM stages s
    CROSS JOIN LATERAL (
        SELECT application_id FROM stage_transitions
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = s.business_unit_id
          AND to_stage_id = s.id AND moved_at >= to_timestamp($3::float8 / 1000000)
          AND moved_at <= to_timestamp($5::float8 / 1000000)
        OFFSET 0
    ) t
    WHERE s.rank >= 3
    GROUP BY t.application_id
)"
    };
}

/// The cohort of a statement that tests only interview or a hire: the `stages`, `created` and
/// `reached` entries of a `WITH` list. `created` has one row per application, its creation
/// transition (ADR 0021 A1), so nothing groups the whole cohort. Ends after the `reached` entry.
macro_rules! created_and_reached {
    () => {
        concat!(
            crate::analytics::sql::stages!(),
            r"), created AS (
    SELECT t.application_id, s.job_id
    FROM stages s
    CROSS JOIN LATERAL (
        SELECT application_id FROM stage_transitions
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = s.business_unit_id
          AND to_stage_id = s.id AND moved_at >= to_timestamp($3::float8 / 1000000)
          AND moved_at < to_timestamp($4::float8 / 1000000)
          AND moved_at <= to_timestamp($5::float8 / 1000000)
          AND from_stage_id IS NULL
        OFFSET 0
    ) t
), ",
            crate::analytics::sql::reached!()
        )
    };
}

/// The cohort: the applications created in the period, each with its creation time, first hire
/// time, furthest active position, and furthest default stage key as a rank (`applied` 1 to
/// `offer` 4, `hired` 5). Opens a `WITH` list and ends with the `progress` entry.
///
/// A statement that reads fewer of these values writes its own `progress` over `moves!`, with the
/// same `HAVING`: at volume, the unused aggregates cost more than the scan.
macro_rules! cohort {
    () => {
        concat!(
            crate::analytics::sql::moves!(),
            r", progress AS MATERIALIZED (
    SELECT application_id, business_unit_id, job_id,
           min(moved_at) FILTER (WHERE from_stage_id IS NULL) AS created_at,
           min(moved_at) FILTER (WHERE category = 'hired') AS hired_at,
           max(position) FILTER (WHERE category = 'active') AS furthest,
           max(rank) AS rank
    FROM moves
    GROUP BY application_id, business_unit_id, job_id
    HAVING min(moved_at) FILTER (WHERE from_stage_id IS NULL) < to_timestamp($4::float8 / 1000000)
)"
        )
    };
}

/// The applications whose first hire is in the period, as the `hires` entry of a `WITH` list.
macro_rules! hires {
    () => {
        r"hires AS MATERIALIZED (
    SELECT t.application_id, s.business_unit_id, s.job_id, min(t.moved_at) AS hired_at
    FROM pipeline_stages s
    CROSS JOIN LATERAL (
        SELECT application_id, moved_at FROM stage_transitions
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = s.business_unit_id
          AND to_stage_id = s.id AND moved_at < to_timestamp($4::float8 / 1000000)
          AND moved_at <= to_timestamp($5::float8 / 1000000)
        OFFSET 0
    ) t
    WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = ANY($2)
      AND s.category = 'hired' AND ($6::uuid IS NULL OR s.job_id = $6)
    GROUP BY t.application_id, s.business_unit_id, s.job_id
    HAVING min(t.moved_at) >= to_timestamp($3::float8 / 1000000)
)"
    };
}

/// The openings filled in the period with their `time_to_fill` in whole seconds, as the `fills`
/// entry of a `WITH` list.
macro_rules! fills {
    () => {
        r"fills AS MATERIALIZED (
    SELECT o.job_id,
           floor(extract(epoch FROM o.filled_at)
                 - extract(epoch FROM greatest(o.created_at, coalesce(a.first, j.opened_at)))) AS seconds
    FROM job_openings o
    JOIN jobs j ON j.organization_id = $1 AND j.business_unit_id = o.business_unit_id AND j.id = o.job_id
    LEFT JOIN LATERAL (
        SELECT min(decided_at) AS first FROM job_approvals
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = o.business_unit_id
          AND job_id = o.job_id AND decision = 'approved'
    ) a ON true
    WHERE /*tenant*/o.organization_id = $1 AND o.business_unit_id = ANY($2)
      AND ($6::uuid IS NULL OR o.job_id = $6)
      AND o.status = 'filled' AND o.filled_at >= to_timestamp($3::float8 / 1000000)
      AND o.filled_at < to_timestamp($4::float8 / 1000000) AND o.filled_at <= to_timestamp($5::float8 / 1000000)
)"
    };
}

/// The count, median, and mean of the `seconds` of a relation in a unit of `$unit` seconds, the
/// median exact (ADR 0021 A2). Selects from `{relation}`.
macro_rules! duration_in {
    ($unit:literal, $relation:literal) => {
        concat!(
            "SELECT n, veytor_round2(sorted[(n + 1) / 2] + sorted[n / 2 + 1], 2 * ",
            $unit,
            "), veytor_round2(total, n * ",
            $unit,
            ") FROM (SELECT array_agg(seconds ORDER BY seconds) AS sorted, count(*) AS n, \
             sum(seconds) AS total FROM ",
            $relation,
            ") AS d"
        )
    };
}

pub(super) use {cohort, created_and_reached, duration_in, fills, hires, moves, reached, stages};
