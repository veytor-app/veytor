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

-- The set-based form of `talvoro_consent_active` (ADR 0012 section 5), for statements that count
-- or list a whole organization: every (unit, candidate, purpose) whose latest ledger row
-- satisfies the predicate. It holds the same six conditions, as joins, and a change to one of
-- the two changes both.
--
-- SECURITY INVOKER (the default), so row-level security applies. No `SET` and not `STRICT`, so
-- PostgreSQL inlines it into the calling statement.
CREATE FUNCTION public.veytor_active_consents(p_org uuid, p_units uuid[], p_at timestamptz)
    RETURNS TABLE (business_unit_id uuid, candidate_id uuid, purpose text)
    LANGUAGE sql STABLE PARALLEL SAFE
    AS $$
    SELECT g.business_unit_id, g.candidate_id, g.purpose
    FROM public.privacy_consents g
    JOIN public.business_units u
      ON u.organization_id = p_org AND u.id = g.business_unit_id
    JOIN public.candidates k
      ON k.organization_id = p_org AND k.business_unit_id = g.business_unit_id
     AND k.id = g.candidate_id AND k.anonymized_at IS NULL
    LEFT JOIN public.consent_notice_minimums m
      ON m.country_code = u.country_code AND m.purpose = g.purpose
    WHERE g.organization_id = p_org
      AND g.business_unit_id = ANY(p_units)
      AND g.action = 'granted'
      AND (g.expires_at IS NULL OR g.expires_at > p_at)
      AND g.notice_version >= COALESCE(m.min_version, 1)
      AND NOT EXISTS (
          SELECT 1 FROM public.privacy_consents n
          WHERE n.organization_id = g.organization_id
            AND n.business_unit_id = g.business_unit_id
            AND n.candidate_id = g.candidate_id
            AND n.purpose = g.purpose
            AND n.occurred_at > g.occurred_at)
      AND NOT EXISTS (
          SELECT 1 FROM public.privacy_requests r
          WHERE r.organization_id = p_org
            AND r.business_unit_id = g.business_unit_id
            AND r.candidate_id = g.candidate_id
            AND r.kind = 'erasure'
            AND r.status = 'scheduled')
$$;

COMMENT ON FUNCTION public.veytor_active_consents(uuid, uuid[], timestamptz) IS
    'The set-based form of talvoro_consent_active (ADR 0012 section 5): every active (unit, candidate, purpose) of the units. SECURITY INVOKER, so row-level security applies.';
