-- Recruiting analytics (docs/specs/recruiting-analytics-and-spam-clusters.md; ADR 0021 A1, A2).

-- The one rounding rule of the analytics metrics (spec §6.2): `num / den` to hundredths, half
-- away from zero, on exact integers. `den` is never negative; a zero `den` has no value.
CREATE FUNCTION public.veytor_round2(num numeric, den numeric) RETURNS text
    LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE
    AS $$
    SELECT CASE WHEN den <> 0 THEN
        round(sign(num) * div(200 * abs(num) + den, 2 * den) * 0.01, 2)::text
    END
$$;

-- Hire times, the cohort, and furthest positions read `stage_transitions` by target stage and
-- time. An installation with a large table can create it `CONCURRENTLY` first
-- (docs/deployment/database.md).
CREATE INDEX IF NOT EXISTS stage_transitions_analytics_idx
    ON stage_transitions (organization_id, business_unit_id, to_stage_id, moved_at)
    INCLUDE (application_id, from_stage_id);

-- The tenant policies call these two functions, and a function is parallel unsafe unless it says
-- otherwise, so no statement on a tenant table could use parallel workers. Both only read a
-- transaction-local setting, which PostgreSQL copies to its workers. The consent counts of
-- Talent Pool & Privacy Health need the workers to meet their budget (spec §10).
ALTER FUNCTION public.talvoro_current_organization() PARALLEL SAFE;
ALTER FUNCTION public.talvoro_system_access() PARALLEL SAFE;
