-- MEASUREMENT PROTOTYPE, never merged: a stored search key and a covering index for the board search.
ALTER TABLE candidates ADD COLUMN search_key text
    GENERATED ALWAYS AS (public.talvoro_candidate_search_key(full_name, email)) STORED;
DROP INDEX candidates_search_idx;
CREATE INDEX candidates_search_idx ON candidates USING gin
    (organization_id, business_unit_id, search_key gin_trgm_ops);
CREATE UNIQUE INDEX applications_search_idx ON applications
    (organization_id, business_unit_id, job_id, candidate_id)
    INCLUDE (current_stage_id, stage_entered_at, id);
GRANT SELECT (search_key) ON candidates TO talvoro_search_owner;
GRANT CREATE ON SCHEMA public TO talvoro_search_owner;
SET LOCAL ROLE talvoro_search_owner;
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
RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM talvoro_search_owner;
