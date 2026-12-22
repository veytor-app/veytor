-- Pipeline storage (pipeline-and-scorecards spec §5; ADR 0008 §§1, 5, and 6).
CREATE TABLE pipeline_stages (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    category text NOT NULL CHECK (category IN ('active', 'hired', 'rejected')),
    default_key text,
    name text CHECK (name IS NULL OR (char_length(name) BETWEEN 1 AND 60 AND name = btrim(name))),
    position text COLLATE "C" NOT NULL CHECK (position ~ '^[0-9A-Za-z]*[1-9A-Za-z]$'),
    entry_automations_json jsonb NOT NULL DEFAULT '[]'
        CHECK (CASE WHEN jsonb_typeof(entry_automations_json) = 'array'
                    THEN jsonb_array_length(entry_automations_json) <= 5 ELSE false END),
    archived_at timestamptz,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    CHECK (name IS NOT NULL OR default_key IS NOT NULL),
    CHECK (default_key IS NULL OR
           (category = 'active' AND default_key IN ('applied', 'screening', 'interview', 'offer'))
           OR (category IN ('hired', 'rejected') AND default_key = category)),
    CHECK (category = 'active' OR
           (archived_at IS NULL AND
            ((category = 'hired' AND position = 'x') OR (category = 'rejected' AND position = 'y')))),
    UNIQUE (organization_id, business_unit_id, job_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id)
        REFERENCES jobs (organization_id, business_unit_id, id),
    EXCLUDE USING btree (job_id WITH =, position WITH =)
        WHERE (archived_at IS NULL AND category = 'active')
        DEFERRABLE INITIALLY DEFERRED
);

CREATE UNIQUE INDEX pipeline_stages_terminal_idx
    ON pipeline_stages (job_id, category) WHERE category IN ('hired', 'rejected');

CREATE TABLE applications (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    current_stage_id uuid NOT NULL,
    stage_entered_at timestamptz NOT NULL,
    source text NOT NULL CHECK (source = 'staff'),
    created_by jsonb NOT NULL
        CHECK (jsonb_typeof(created_by) = 'object'
               AND created_by = jsonb_build_object('kind', created_by -> 'kind', 'id', created_by -> 'id')
               AND (created_by ->> 'kind' IN ('user', 'api_key')) IS TRUE
               AND (created_by ->> 'id' ~*
                    '^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$') IS TRUE),
    automations_held boolean NOT NULL DEFAULT false,
    scorecards_requested smallint NOT NULL DEFAULT 0 CHECK (scorecards_requested >= 0),
    scorecards_submitted smallint NOT NULL DEFAULT 0 CHECK (scorecards_submitted >= 0),
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    UNIQUE (job_id, candidate_id),
    UNIQUE (organization_id, business_unit_id, job_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id)
        REFERENCES jobs (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id, current_stage_id)
        REFERENCES pipeline_stages (organization_id, business_unit_id, job_id, id)
) WITH (
    autovacuum_vacuum_scale_factor = 0.01,
    autovacuum_vacuum_insert_scale_factor = 0.01,
    autovacuum_analyze_scale_factor = 0.01
);

CREATE INDEX applications_board_idx
    ON applications (organization_id, business_unit_id, job_id, current_stage_id, stage_entered_at, id);
CREATE INDEX applications_board_requested_idx
    ON applications (organization_id, business_unit_id, job_id, current_stage_id, stage_entered_at, id)
    WHERE scorecards_requested > 0;
CREATE INDEX applications_board_submitted_idx
    ON applications (organization_id, business_unit_id, job_id, current_stage_id, stage_entered_at, id)
    WHERE scorecards_submitted > 0;

CREATE TABLE stage_transitions (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    application_id uuid NOT NULL,
    from_stage_id uuid,
    to_stage_id uuid NOT NULL,
    moved_by jsonb NOT NULL
        CHECK (jsonb_typeof(moved_by) = 'object'
               AND moved_by = jsonb_build_object('kind', moved_by -> 'kind', 'id', moved_by -> 'id')
               AND (moved_by ->> 'kind' IN ('user', 'api_key')) IS TRUE
               AND (moved_by ->> 'id' ~*
                    '^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$') IS TRUE),
    bulk_move_id uuid,
    moved_at timestamptz NOT NULL,
    FOREIGN KEY (organization_id, business_unit_id, job_id, application_id)
        REFERENCES applications (organization_id, business_unit_id, job_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id, from_stage_id)
        REFERENCES pipeline_stages (organization_id, business_unit_id, job_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id, to_stage_id)
        REFERENCES pipeline_stages (organization_id, business_unit_id, job_id, id)
);

CREATE INDEX stage_transitions_history_idx
    ON stage_transitions (organization_id, business_unit_id, job_id, application_id, moved_at DESC, id DESC);

ALTER TABLE pipeline_stages ENABLE ROW LEVEL SECURITY;
ALTER TABLE pipeline_stages FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON pipeline_stages
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));

ALTER TABLE applications ENABLE ROW LEVEL SECURITY;
ALTER TABLE applications FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON applications
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));

ALTER TABLE stage_transitions ENABLE ROW LEVEL SECURITY;
ALTER TABLE stage_transitions FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON stage_transitions
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));

REVOKE UPDATE, DELETE, TRUNCATE ON stage_transitions FROM PUBLIC;
DO $$
DECLARE
    grantee_name text;
BEGIN
    FOR grantee_name IN
        SELECT DISTINCT g.grantee
        FROM information_schema.role_table_grants g
        WHERE g.table_schema = current_schema()
          AND g.table_name = 'stage_transitions'
          AND g.privilege_type IN ('UPDATE', 'DELETE', 'TRUNCATE')
          AND g.grantee <> (SELECT pg_get_userbyid(relowner)
                            FROM pg_class WHERE oid = 'stage_transitions'::regclass)
    LOOP
        EXECUTE format('REVOKE UPDATE, DELETE, TRUNCATE ON stage_transitions FROM %I', grantee_name);
    END LOOP;
END
$$;

CREATE TRIGGER stage_transitions_append_only
    BEFORE UPDATE OR DELETE ON stage_transitions
    FOR EACH ROW EXECUTE FUNCTION talvoro_append_only();
CREATE TRIGGER stage_transitions_no_truncate
    BEFORE TRUNCATE ON stage_transitions
    FOR EACH STATEMENT EXECUTE FUNCTION talvoro_append_only();

-- Both the source and target force RLS. System scope lasts only for the migration transaction.
SELECT set_config('talvoro.system_access', 'on', true);

INSERT INTO pipeline_stages
    (id, organization_id, business_unit_id, job_id, category, default_key, position, created_at, updated_at)
SELECT gen_random_uuid(), jobs.organization_id, jobs.business_unit_id, jobs.id,
       defaults.category, defaults.default_key, defaults.position, now(), now()
FROM jobs
CROSS JOIN (VALUES
    ('active', 'applied', 'C'),
    ('active', 'screening', 'O'),
    ('active', 'interview', 'b'),
    ('active', 'offer', 'n'),
    ('hired', 'hired', 'x'),
    ('rejected', 'rejected', 'y')
) AS defaults (category, default_key, position);

CREATE EXTENSION IF NOT EXISTS pg_trgm;
CREATE EXTENSION IF NOT EXISTS unaccent;
CREATE EXTENSION IF NOT EXISTS btree_gin;

-- Reindex candidates_search_idx after changes to the dictionary or character classification.
CREATE OR REPLACE FUNCTION public.talvoro_search_fold(text) RETURNS text
    LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE
    AS $$ SELECT lower(public.unaccent('public.unaccent'::regdictionary, $1)) $$;

CREATE OR REPLACE FUNCTION public.talvoro_candidate_search_key(full_name text, email text) RETURNS text
    LANGUAGE sql IMMUTABLE PARALLEL SAFE
    AS $$ SELECT public.talvoro_search_fold(coalesce($1, '') || ' ' || coalesce($2, '')) $$;

CREATE INDEX IF NOT EXISTS candidates_search_idx ON candidates USING gin
    (organization_id, business_unit_id, public.talvoro_candidate_search_key(full_name, email) gin_trgm_ops);
