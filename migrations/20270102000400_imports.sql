-- The migration importer's batches and rows (migration importer spec §5, ADR 0024 A1).
--
-- The file content a batch holds (`columns`, `suggested_mapping`, `mapping`, the object and every
-- row's `values`) is candidate PII. It is null once `purged_at` is set. What remains is counts,
-- lines, actions, codes, record IDs and digests.

-- The target of the rows' composite reference to the application they created or joined.
ALTER TABLE applications
    ADD CONSTRAINT applications_unit_key UNIQUE (organization_id, business_unit_id, id);

CREATE TABLE import_batches (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid NOT NULL,
    status text NOT NULL CHECK (status IN ('inspecting', 'needs_mapping', 'validating',
        'previewed', 'committing', 'completed', 'cancelled', 'failed', 'expired')),
    format text CHECK (format IN ('csv', 'json')),
    encoding text CHECK (encoding IN ('utf-8', 'windows-1252')),
    delimiter text CHECK (delimiter IN (',', ';', E'\t', '|')),
    object_key text CHECK (char_length(object_key) BETWEEN 1 AND 1024),
    size_bytes bigint CHECK (size_bytes BETWEEN 0 AND 26214400),
    file_digest bytea NOT NULL CHECK (octet_length(file_digest) = 32),
    mapping_digest bytea CHECK (octet_length(mapping_digest) = 32),
    row_count bigint CHECK (row_count >= 0),
    processed_rows bigint NOT NULL DEFAULT 0 CHECK (processed_rows >= 0),
    columns jsonb CHECK (jsonb_typeof(columns) = 'array'),
    suggested_mapping jsonb CHECK (jsonb_typeof(suggested_mapping) = 'object'),
    mapping jsonb CHECK (jsonb_typeof(mapping) = 'object'),
    mapping_revision integer NOT NULL DEFAULT 0 CHECK (mapping_revision >= 0),
    preview_revision integer CHECK (preview_revision >= 0),
    summary jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(summary) = 'object'),
    stop_requested_at timestamptz,
    failure_code text CHECK (failure_code ~ '^[a-z_]+(\.[a-z_]+)?$'),
    confirmation_version integer CHECK (confirmation_version >= 1),
    created_by uuid NOT NULL,
    committed_by uuid,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    committed_at timestamptz,
    finished_at timestamptz,
    expires_at timestamptz NOT NULL,
    purged_at timestamptz,
    UNIQUE (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id)
        REFERENCES business_units (organization_id, id),
    FOREIGN KEY (organization_id, created_by) REFERENCES users (organization_id, id),
    FOREIGN KEY (organization_id, committed_by) REFERENCES users (organization_id, id),
    CHECK (purged_at IS NULL OR (object_key IS NULL AND size_bytes IS NULL AND format IS NULL
        AND encoding IS NULL AND delimiter IS NULL AND columns IS NULL
        AND suggested_mapping IS NULL AND mapping IS NULL))
);

CREATE UNIQUE INDEX import_batches_one_commit_per_unit
    ON import_batches (organization_id, business_unit_id) WHERE status = 'committing';

CREATE INDEX import_batches_list_idx
    ON import_batches (organization_id, business_unit_id, created_at DESC, id DESC);

CREATE TABLE import_rows (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid NOT NULL,
    batch_id uuid NOT NULL,
    line bigint NOT NULL CHECK (line >= 1),
    "values" jsonb CHECK (jsonb_typeof("values") = 'object'),
    preview_action text NOT NULL CHECK (preview_action IN ('create', 'merge', 'skip', 'error')),
    preview_errors jsonb NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(preview_errors) = 'array'),
    preview_warnings jsonb NOT NULL DEFAULT '[]'
        CHECK (jsonb_typeof(preview_warnings) = 'array'),
    matched_on text[] NOT NULL DEFAULT '{}',
    skip_reason text CHECK (skip_reason IN ('already_imported', 'no_change')),
    target_candidate_id uuid,
    target_line bigint CHECK (target_line >= 1),
    committed_action text
        CHECK (committed_action IN ('created', 'merged', 'skipped', 'error')),
    committed_errors jsonb NOT NULL DEFAULT '[]'
        CHECK (jsonb_typeof(committed_errors) = 'array'),
    committed_warnings jsonb NOT NULL DEFAULT '[]'
        CHECK (jsonb_typeof(committed_warnings) = 'array'),
    candidate_id uuid,
    application_id uuid,
    applications_added integer NOT NULL DEFAULT 0 CHECK (applications_added >= 0),
    keys_added integer NOT NULL DEFAULT 0 CHECK (keys_added >= 0),
    UNIQUE (organization_id, business_unit_id, batch_id, line),
    FOREIGN KEY (organization_id, business_unit_id, batch_id)
        REFERENCES import_batches (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id, target_candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id, application_id)
        REFERENCES applications (organization_id, business_unit_id, id)
);

-- One row for each batch and candidate that a row of the batch names as target, result or
-- conflict: an erasure finds the batches that hold something about a person through it. The key
-- starts with the candidate. An array with a GIN index cannot do this, because `@>` is not
-- leakproof, so under forced row-level security no query can use the index.
CREATE TABLE import_batch_candidates (
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    batch_id uuid NOT NULL,
    PRIMARY KEY (organization_id, business_unit_id, candidate_id, batch_id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id, batch_id)
        REFERENCES import_batches (organization_id, business_unit_id, id)
);

ALTER TABLE import_batches ENABLE ROW LEVEL SECURITY;
ALTER TABLE import_batches FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON import_batches
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));

ALTER TABLE import_rows ENABLE ROW LEVEL SECURITY;
ALTER TABLE import_rows FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON import_rows
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));

ALTER TABLE import_batch_candidates ENABLE ROW LEVEL SECURITY;
ALTER TABLE import_batch_candidates FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON import_batch_candidates
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));
