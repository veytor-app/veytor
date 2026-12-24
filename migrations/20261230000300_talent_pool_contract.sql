-- Talent pool storage (talent-pool-search-and-rediscovery §§5.1–5.4; ADR 0012 sections 1 and 2).
-- Storage only: the jobs, the search statement, and the index executor that use these rows come
-- later.

-- Iterative index scans need pgvector 0.8.0 (ADR 0012 section 2).
DO $$
BEGIN
    IF (SELECT string_to_array(extversion, '.')::int[] < ARRAY[0, 8, 0]
        FROM pg_extension WHERE extname = 'vector') THEN
        RAISE EXCEPTION 'talent pool search needs pgvector 0.8.0 or later';
    END IF;
END
$$;

-- Job preferences, stated by staff (§5.3).
ALTER TABLE candidates
    ADD COLUMN desired_pay_min_cents bigint
        CHECK (desired_pay_min_cents BETWEEN 0 AND 100000000000),
    ADD COLUMN desired_pay_currency text CHECK (desired_pay_currency ~ '^[A-Z]{3}$'),
    ADD COLUMN desired_pay_period text
        CHECK (desired_pay_period IN ('year', 'month', 'week', 'day', 'hour')),
    ADD COLUMN desired_contract_types text[] NOT NULL DEFAULT '{}'
        CHECK (cardinality(desired_contract_types) <= 10),
    ADD CONSTRAINT candidates_desired_pay_whole CHECK (
        num_nulls(desired_pay_min_cents, desired_pay_currency, desired_pay_period) IN (0, 3));

CREATE TABLE talent_profiles (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    resume_parse_id uuid NOT NULL,
    ai_scoring_grant_id uuid NOT NULL,
    talent_pool_grant_id uuid NOT NULL,
    text_config text NOT NULL CHECK (text_config IN ('english', 'portuguese', 'simple')),
    -- Candidate PII, as are the skill keys.
    search_document tsvector NOT NULL,
    skill_keys text[] NOT NULL,
    experience_months integer NOT NULL CHECK (experience_months >= 0),
    country_code text CHECK (country_code ~ '^[A-Z]{2}$'),
    latitude double precision CHECK (latitude BETWEEN -90 AND 90),
    longitude double precision CHECK (longitude BETWEEN -180 AND 180),
    location_source text CHECK (location_source IN ('candidate', 'resume')),
    index_version smallint NOT NULL,
    built_from_digest bytea NOT NULL CHECK (octet_length(built_from_digest) = 32),
    refreshed_at timestamptz NOT NULL,
    CHECK ((latitude IS NULL) = (longitude IS NULL)),
    CHECK ((latitude IS NULL) = (location_source IS NULL)),
    UNIQUE (organization_id, business_unit_id, candidate_id),
    UNIQUE (organization_id, business_unit_id, candidate_id, id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id, resume_parse_id)
        REFERENCES resume_parses (organization_id, business_unit_id, candidate_id, id)
        ON DELETE CASCADE
);

CREATE INDEX talent_profiles_unit_idx ON talent_profiles
    (organization_id, business_unit_id, experience_months DESC, candidate_id);
CREATE INDEX talent_profiles_search_idx ON talent_profiles USING gin (search_document);
CREATE INDEX talent_profiles_skills_idx ON talent_profiles USING gin (skill_keys);

-- No dimension typmod and no vector index here: each HNSW graph holds one registered scope and
-- the index executor builds it (ADR 0012 section 2).
CREATE TABLE talent_profile_embeddings (
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    talent_profile_id uuid NOT NULL,
    text_digest bytea NOT NULL CHECK (octet_length(text_digest) = 32),
    model text NOT NULL CHECK (char_length(model) BETWEEN 1 AND 200),
    dimensions integer NOT NULL CHECK (dimensions BETWEEN 1 AND 16000),
    config_digest text NOT NULL CHECK (config_digest ~ '^[0-9a-f]{64}$'),
    embedding vector NOT NULL,
    ai_scoring_grant_id uuid NOT NULL,
    talent_pool_grant_id uuid NOT NULL,
    CHECK (vector_dims(embedding) = dimensions),
    PRIMARY KEY (talent_profile_id, model),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id, talent_profile_id)
        REFERENCES talent_profiles (organization_id, business_unit_id, candidate_id, id)
        ON DELETE CASCADE
);

CREATE INDEX talent_profile_embeddings_scope_idx ON talent_profile_embeddings
    (organization_id, business_unit_id, config_digest, dimensions);

-- A cache of query embeddings. No text is stored. The unit is part of the key, so a unit never
-- reads another unit's entry (§5.4).
CREATE TABLE talent_query_embeddings (
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    config_digest text NOT NULL CHECK (config_digest ~ '^[0-9a-f]{64}$'),
    text_digest bytea NOT NULL CHECK (octet_length(text_digest) = 32),
    model text NOT NULL CHECK (char_length(model) BETWEEN 1 AND 200),
    dimensions integer NOT NULL CHECK (dimensions BETWEEN 1 AND 16000),
    embedding vector NOT NULL,
    created_at timestamptz NOT NULL,
    last_used_at timestamptz NOT NULL,
    CHECK (vector_dims(embedding) = dimensions),
    PRIMARY KEY (organization_id, business_unit_id, config_digest, text_digest),
    FOREIGN KEY (organization_id, business_unit_id)
        REFERENCES business_units (organization_id, id) ON DELETE CASCADE
);

CREATE INDEX talent_query_embeddings_unused_idx
    ON talent_query_embeddings (organization_id, last_used_at);

-- One row per dedicated HNSW index. No foreign key to the unit: the row of a deleted unit stays
-- until the executor has dropped its index.
CREATE TABLE talent_hnsw_indexes (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    config_digest text NOT NULL CHECK (config_digest ~ '^[0-9a-f]{64}$'),
    -- pgvector indexes at most 4,000 dimensions, as halfvec.
    dimensions integer NOT NULL CHECK (dimensions BETWEEN 1 AND 4000),
    state text NOT NULL CHECK (state IN ('building', 'ready', 'dropping')),
    created_at timestamptz NOT NULL,
    state_changed_at timestamptz NOT NULL,
    UNIQUE (organization_id, business_unit_id, config_digest, dimensions)
);

DO $$
DECLARE
    table_name text;
BEGIN
    FOREACH table_name IN ARRAY ARRAY['talent_profiles', 'talent_profile_embeddings',
        'talent_query_embeddings', 'talent_hnsw_indexes']
    LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', table_name);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', table_name);
        EXECUTE format(
            'CREATE POLICY tenant_isolation ON %I
                 USING (organization_id = (SELECT talvoro_current_organization())
                        OR (SELECT talvoro_system_access()))
                 WITH CHECK (organization_id = (SELECT talvoro_current_organization())
                        OR (SELECT talvoro_system_access()))', table_name);
    END LOOP;
END
$$;

-- TRUNCATE ignores row-level security, so no role may clear the embeddings of every
-- organization at once. Installed with or without the index role.
CREATE FUNCTION talvoro_no_truncate() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    RAISE EXCEPTION '% cannot be truncated', TG_TABLE_NAME USING ERRCODE = '55000';
END
$$;

CREATE TRIGGER talent_profile_embeddings_no_truncate
    BEFORE TRUNCATE ON talent_profile_embeddings
    FOR EACH STATEMENT EXECUTE FUNCTION talvoro_no_truncate();

-- The index role owns the embeddings table, so the index executor can build and drop its HNSW
-- indexes without the owner's credential (ADR 0012 section 2). A single-role install has no such
-- role and keeps its owner. docs/deployment/database.md repeats these statements for a role that
-- is created later.
DO $$
BEGIN
    IF to_regrole('talvoro_index') IS NOT NULL THEN
        -- CREATE INDEX needs CREATE on the schema, and so does taking ownership.
        GRANT CREATE ON SCHEMA public TO talvoro_index;
        GRANT SELECT, UPDATE, DELETE ON talent_hnsw_indexes TO talvoro_index;
        ALTER TABLE talent_profile_embeddings OWNER TO talvoro_index;
        REVOKE TRUNCATE ON talent_profile_embeddings FROM talvoro_index;
    END IF;
END
$$;
