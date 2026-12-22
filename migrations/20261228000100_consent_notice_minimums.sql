-- Consent notice minimums and the shared consent predicate
-- (docs/adr/0012-talent-pool-search-and-rediscovery.md section 5; ATS-007 C5).
--
-- consent_notice_minimums is a reference table of Country Pack values, not tenant data: a
-- minimum is a property of a country and a purpose, never of a tenant, so the table has no
-- organization_id and no row-level security (ADR 0003 section 1 applies only to tables that
-- carry tenant data). The API and the worker upsert their packs into it at startup, before they
-- serve, with GREATEST: a process can raise a minimum and can never lower it, so an older
-- process that starts after a newer one cannot undo what the newer one installed.
--
-- The serving role (the API and worker login role, docs/deployment/database.md) reads the
-- table, raises a minimum, and inserts one. It never deletes a row: a country a pack drops
-- keeps its row, which is harmless.

CREATE TABLE consent_notice_minimums (
    country_code text NOT NULL CHECK (country_code ~ '^[A-Z]{2}$'),
    purpose text NOT NULL CHECK (purpose IN ('ai_scoring', 'interview_recording', 'talent_pool')),
    min_version integer NOT NULL CHECK (min_version >= 1),
    PRIMARY KEY (country_code, purpose)
);

-- The serving role keeps SELECT, INSERT, and UPDATE (the startup upsert), and loses DELETE and
-- TRUNCATE. A deployment gives it its baseline grants through ALTER DEFAULT PRIVILEGES
-- (docs/deployment/database.md), so every non-owner grantee of this table is such a role: each
-- one is granted exactly the three it needs and had its DELETE and TRUNCATE revoked. Roles
-- that can already read the consent ledger are included even without a default grant.
REVOKE DELETE, TRUNCATE ON consent_notice_minimums FROM PUBLIC;
DO $$
DECLARE
    grantee_name text;
BEGIN
    FOR grantee_name IN
        SELECT DISTINCT g.grantee
        FROM information_schema.role_table_grants g
        WHERE g.table_schema = current_schema()
          AND g.table_name = 'consent_notice_minimums'
          AND g.grantee <> 'PUBLIC'
          AND g.grantee <> (SELECT pg_get_userbyid(c.relowner)
                            FROM pg_class c WHERE c.oid = 'consent_notice_minimums'::regclass)
        UNION
        SELECT r.rolname
        FROM pg_roles r
        WHERE NOT r.rolsuper AND r.rolname !~ '^pg_'
          AND r.rolname <> (SELECT pg_get_userbyid(c.relowner)
                            FROM pg_class c WHERE c.oid = 'consent_notice_minimums'::regclass)
          AND has_table_privilege(r.oid, 'public.privacy_consents', 'SELECT')
    LOOP
        EXECUTE format('REVOKE DELETE, TRUNCATE ON consent_notice_minimums FROM %I', grantee_name);
        EXECUTE format('GRANT SELECT, INSERT, UPDATE ON consent_notice_minimums TO %I', grantee_name);
    END LOOP;
END
$$;

-- The one consent predicate of ADR 0012 section 5, and the guard's definition in SQL. It is
-- true when all six conditions of the ADR hold:
--
--   1. p_grant is a `granted` ledger row of that candidate and purpose;
--   2. it is the latest row of the (candidate, purpose) pair;
--   3. it has not expired at p_at;
--   4. its notice version is at least the minimum for the unit's country and the purpose
--      (a country with no row is at the lowest version any notice can have, 1);
--   5. the candidate is not anonymized;
--   6. no privacy_requests row of kind `erasure` and status `scheduled` exists for the
--      candidate (a scheduled erasure under a legal hold counts as no consent).
--
-- SECURITY INVOKER (the default): forced row-level security applies to the caller, so a
-- grant of another organization is invisible and the answer is false.
CREATE FUNCTION public.talvoro_consent_active(
    p_org uuid, p_unit uuid, p_candidate uuid, p_purpose text, p_grant uuid, p_at timestamptz
) RETURNS boolean
    LANGUAGE sql STABLE PARALLEL SAFE
    AS $$
    SELECT EXISTS (
        SELECT 1
        FROM public.privacy_consents g
        WHERE g.organization_id = p_org
          AND g.business_unit_id = p_unit
          AND g.candidate_id = p_candidate
          AND g.purpose = p_purpose
          AND g.id = p_grant
          AND g.action = 'granted'
          AND (g.expires_at IS NULL OR g.expires_at > p_at)
          AND NOT EXISTS (
              SELECT 1 FROM public.privacy_consents n
              WHERE n.organization_id = g.organization_id
                AND n.business_unit_id = g.business_unit_id
                AND n.candidate_id = g.candidate_id
                AND n.purpose = g.purpose
                AND n.occurred_at > g.occurred_at)
          AND g.notice_version >= COALESCE((
              SELECT m.min_version
              FROM public.consent_notice_minimums m
              JOIN public.business_units u ON u.country_code = m.country_code
              WHERE u.organization_id = p_org AND u.id = p_unit
                AND m.purpose = p_purpose), 1)
          AND EXISTS (
              SELECT 1 FROM public.candidates k
              WHERE k.organization_id = p_org
                AND k.business_unit_id = p_unit
                AND k.id = p_candidate
                AND k.anonymized_at IS NULL)
          AND NOT EXISTS (
              SELECT 1 FROM public.privacy_requests r
              WHERE r.organization_id = p_org
                AND r.business_unit_id = p_unit
                AND r.candidate_id = p_candidate
                AND r.kind = 'erasure'
                AND r.status = 'scheduled')
    )
$$;

COMMENT ON FUNCTION public.talvoro_consent_active(uuid, uuid, uuid, text, uuid, timestamptz) IS
    'The consent predicate of ADR 0012 section 5: whether the grant is the latest, unexpired, notice-valid granted row of a non-anonymized candidate with no scheduled erasure. SECURITY INVOKER, so row-level security applies.';
