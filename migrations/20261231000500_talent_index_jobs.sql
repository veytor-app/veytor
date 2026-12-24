-- What the talent index jobs keep between runs (ADR 0012 section 1).

-- One durable backfill per organization and index version: `claimed_version` is the version a
-- backfill runs for, `cursor` the last candidate it enqueued, and `index_version` the version the
-- last finished backfill built.
CREATE TABLE talent_index_state (
    organization_id uuid PRIMARY KEY REFERENCES organizations (id),
    index_version smallint NOT NULL DEFAULT 0,
    claimed_version smallint NOT NULL,
    claimed_at timestamptz NOT NULL,
    cursor uuid,
    backfilled_at timestamptz
);

-- The refresh that is calling the provider for a candidate, so another with the same input waits
-- for its result and pays for no second call. A lease, not a lock: no transaction is open during
-- the call.
CREATE TABLE talent_refresh_claims (
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    input_digest bytea NOT NULL CHECK (octet_length(input_digest) = 32),
    claim_id uuid NOT NULL,
    claimed_until timestamptz NOT NULL,
    PRIMARY KEY (organization_id, business_unit_id, candidate_id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id)
);

DO $$
DECLARE
    table_name text;
BEGIN
    FOREACH table_name IN ARRAY ARRAY['talent_index_state', 'talent_refresh_claims']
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
