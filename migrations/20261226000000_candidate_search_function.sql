-- ATS-004 S7: the board's name and email search (spec pipeline-and-scorecards 7.11, ADR 0003
-- section 7, ADR 0008 section 6).
--
-- Row-level security puts the tenant policy ahead of every user qual, and PostgreSQL pushes a qual
-- into an index only when it is leakproof. Neither the LIKE operator nor the folding functions are,
-- so under the policy the trigram index candidates_search_idx serves only the organization and
-- unit columns and every candidate of the unit is rechecked. This one function is the exception:
-- a SECURITY DEFINER function owned by a dedicated role that has BYPASSRLS and nothing else. It
-- takes the organization, the business unit and the term, and:
--   * returns nothing unless the organization is the one the session's tenant transaction was
--     opened for (talvoro_current_organization(), the value the tenant policy compares), so a
--     caller can never name another organization;
--   * filters candidates on both tenant keys;
--   * returns candidate IDs only, never a name or an email.
-- Without the role, the function stays with the migration owner, row-level security applies to it,
-- and a search is still correct and tenant-scoped, only slower (docs/deployment/database.md).
CREATE OR REPLACE FUNCTION public.talvoro_search_candidates(
    organization uuid, business_unit uuid, term text
) RETURNS SETOF uuid
    LANGUAGE plpgsql STABLE SECURITY DEFINER PARALLEL UNSAFE ROWS 100
    SET search_path = pg_catalog, public
    AS $function$
DECLARE
    pattern text;
BEGIN
    IF organization IS NULL OR business_unit IS NULL OR term IS NULL
       OR organization IS DISTINCT FROM public.talvoro_current_organization() THEN
        RETURN;
    END IF;
    pattern := public.talvoro_search_fold(term);
    -- A term with no run of three letters or digits has no usable trigram: nothing is scanned.
    IF pattern !~ '[[:alnum:]]{3}' THEN
        RETURN;
    END IF;
    pattern := '%' || pg_catalog.replace(pg_catalog.replace(pg_catalog.replace(pattern, '\', '\\'), '%', '\%'), '_', '\_') || '%';
    -- Dynamic, so each call is planned with the actual pattern and can use the trigram index.
    RETURN QUERY EXECUTE
        'SELECT k.id FROM public.candidates k
         WHERE k.organization_id = $1 AND k.business_unit_id = $2
           AND public.talvoro_candidate_search_key(k.full_name, k.email) LIKE $3'
        USING organization, business_unit, pattern;
END
$function$;

COMMENT ON FUNCTION public.talvoro_search_candidates(uuid, uuid, text) IS
    'Board search: candidate IDs of one unit whose name or email contains the folded term. Runs outside row-level security as talvoro_search_owner, bound to the session organization.';

-- Nobody but the roles that can already read candidates may call it: any role can set the tenant
-- setting the policy reads, so a role that cannot read candidates must not get candidate IDs and
-- a substring test on their names through this function.
REVOKE ALL ON FUNCTION public.talvoro_search_candidates(uuid, uuid, text) FROM PUBLIC;

DO $do$
DECLARE
    caller name := current_user;
    grantees name[];
    grantee name;
    delegate boolean;
BEGIN
    SELECT coalesce(array_agg(rolname ORDER BY rolname), '{}') INTO grantees
    FROM pg_roles
    WHERE NOT rolsuper AND rolname <> 'talvoro_search_owner' AND rolname !~ '^pg_'
      AND has_table_privilege(oid, 'public.candidates', 'SELECT');
    delegate := EXISTS (
        SELECT 1 FROM pg_roles
        WHERE rolname = 'talvoro_search_owner' AND rolbypassrls AND NOT rolsuper AND NOT rolcanlogin
    ) AND pg_has_role(current_user, 'talvoro_search_owner', 'SET');
    IF delegate THEN
        -- Only what the function reads, and nothing it could write.
        GRANT SELECT (id, organization_id, business_unit_id, full_name, email)
            ON public.candidates TO talvoro_search_owner;
        -- CREATE on the schema only for the hand-over.
        GRANT CREATE ON SCHEMA public TO talvoro_search_owner;
        ALTER FUNCTION public.talvoro_search_candidates(uuid, uuid, text)
            OWNER TO talvoro_search_owner;
        REVOKE CREATE ON SCHEMA public FROM talvoro_search_owner;
        -- The new owner grants EXECUTE: the hand-over replaced the previous owner's entry.
        SET LOCAL ROLE talvoro_search_owner;
    ELSE
        RAISE NOTICE 'talvoro_search_owner is missing or not usable: board search runs under row-level security; see docs/deployment/database.md';
    END IF;
    FOREACH grantee IN ARRAY grantees LOOP
        EXECUTE format('GRANT EXECUTE ON FUNCTION public.talvoro_search_candidates(uuid, uuid, text) TO %I', grantee);
    END LOOP;
    IF delegate THEN
        EXECUTE format('SET LOCAL ROLE %I', caller);
    END IF;
END
$do$;
