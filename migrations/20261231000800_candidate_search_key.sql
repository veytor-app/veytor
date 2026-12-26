-- ATS-004: cheaper searched board and column reads (ADR 0008 section 6, amendment of 2026-12-24;
-- ADR 0003 section 7).
--
-- The folded name and email become a stored column that PostgreSQL generates in the statement
-- that writes either of them, so no writer can forget it and no code can write it. It is personal
-- data: anonymization clears the name and the email, and the same statement leaves a key of one
-- space. Adding the column rewrites candidates and fills every row, in the upgrade window.
ALTER TABLE candidates ADD COLUMN search_key text
    GENERATED ALWAYS AS (public.talvoro_candidate_search_key(full_name, email)) STORED;

DROP INDEX candidates_search_idx;
CREATE INDEX candidates_search_idx ON candidates USING gin
    (organization_id, business_unit_id, search_key gin_trgm_ops);

-- The searched board reads the matches from one index. It replaces the unique constraint on the
-- job and the candidate and refuses the same duplicates, because a job has one organization and
-- one unit, so a move writes as many indexes as before.
ALTER TABLE applications
    ADD CONSTRAINT applications_job_candidate_key
        UNIQUE (organization_id, business_unit_id, job_id, candidate_id)
        INCLUDE (current_stage_id, stage_entered_at, id),
    DROP CONSTRAINT applications_job_id_candidate_id_key;

-- The search function matches the stored column. Its checks, owner, grants and result stay.
DO $do$
DECLARE
    caller name := current_user;
    owner name;
BEGIN
    SELECT pg_get_userbyid(proowner) INTO owner FROM pg_proc
    WHERE oid = 'public.talvoro_search_candidates(uuid, uuid, text)'::regprocedure;

    -- The search role, when it exists, reads the key and no longer the name or the email.
    IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'talvoro_search_owner') THEN
        REVOKE SELECT (full_name, email) ON public.candidates FROM talvoro_search_owner;
    END IF;
    IF owner = 'talvoro_search_owner' THEN
        GRANT SELECT (search_key) ON public.candidates TO talvoro_search_owner;
        -- Replacing a function needs its owner, with CREATE on the schema.
        GRANT CREATE ON SCHEMA public TO talvoro_search_owner;
        SET LOCAL ROLE talvoro_search_owner;
    END IF;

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
               AND k.search_key LIKE $3'
            USING organization, business_unit, pattern;
    END
    $function$;

    IF owner = 'talvoro_search_owner' THEN
        EXECUTE format('SET LOCAL ROLE %I', caller);
        REVOKE CREATE ON SCHEMA public FROM talvoro_search_owner;
    END IF;
END
$do$;
