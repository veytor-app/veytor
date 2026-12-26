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

-- The consent counts and `anonymized` read the anonymized candidates alone, not every candidate.
CREATE INDEX IF NOT EXISTS candidates_anonymized_idx
    ON candidates (organization_id, business_unit_id, anonymized_at) INCLUDE (id)
    WHERE anonymized_at IS NOT NULL;


-- The set-based form of `talvoro_consent_active` (ADR 0012 section 5), for statements that count
-- or list a whole organization: every (unit, candidate, purpose) whose latest ledger row
-- satisfies the predicate. It holds the same six conditions, as a `DISTINCT ON` pass, joins and
-- two `NOT IN` sets, and a change to one of the two changes both.
--
-- SECURITY INVOKER (the default), so row-level security applies. No `SET` and not `STRICT`, so
-- PostgreSQL inlines it into the calling statement.
CREATE FUNCTION public.veytor_active_consents(p_org uuid, p_units uuid[], p_at timestamptz)
    RETURNS TABLE (business_unit_id uuid, candidate_id uuid, purpose text)
    LANGUAGE sql STABLE PARALLEL SAFE
    AS $$
    SELECT g.business_unit_id, g.candidate_id, g.purpose
    -- The latest ledger row of each (unit, candidate, purpose), from one sorted pass: a lookup
    -- for a later row per grant costs more. The ledger is unique on the time, so there is no tie.
    FROM (
        SELECT DISTINCT ON (c.business_unit_id, c.candidate_id, c.purpose)
               c.business_unit_id, c.candidate_id, c.purpose, c.action, c.expires_at,
               c.notice_version
        FROM public.privacy_consents c
        WHERE c.organization_id = p_org AND c.business_unit_id = ANY(p_units)
        ORDER BY c.business_unit_id, c.candidate_id, c.purpose, c.occurred_at DESC
    ) g
    JOIN public.business_units u
      ON u.organization_id = p_org AND u.id = g.business_unit_id
    LEFT JOIN public.consent_notice_minimums m
      ON m.country_code = u.country_code AND m.purpose = g.purpose
    WHERE g.action = 'granted'
      AND (g.expires_at IS NULL OR g.expires_at > p_at)
      AND g.notice_version >= COALESCE(m.min_version, 1)
      -- Hashed sets rather than joins: row-level security hides the row count from the planner,
      -- which then looks up each grant. A grant's candidate exists (foreign key), so "not
      -- anonymized" is "not among the anonymized".
      AND (g.business_unit_id, g.candidate_id) NOT IN (
          SELECT k.business_unit_id, k.id FROM public.candidates k
          WHERE k.organization_id = p_org AND k.anonymized_at IS NOT NULL)
      AND (g.business_unit_id, g.candidate_id) NOT IN (
          SELECT r.business_unit_id, r.candidate_id FROM public.privacy_requests r
          WHERE r.organization_id = p_org
            AND r.kind = 'erasure'
            AND r.status = 'scheduled')
$$;

COMMENT ON FUNCTION public.veytor_active_consents(uuid, uuid[], timestamptz) IS
    'The set-based form of talvoro_consent_active (ADR 0012 section 5): every active (unit, candidate, purpose) of the units. SECURITY INVOKER, so row-level security applies.';
