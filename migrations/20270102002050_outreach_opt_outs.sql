-- Address stops survive erasure. Only the candidate's own stop links to a person.
CREATE TABLE outreach_opt_outs (
    organization_id uuid NOT NULL REFERENCES organizations (id),
    address_kind text NOT NULL CHECK (address_kind IN ('email', 'phone')),
    address_hash bytea NOT NULL CHECK (octet_length(address_hash) = 32),
    business_unit_id uuid,
    source text NOT NULL CHECK (source IN ('link', 'keyword', 'provider')),
    provider_message_hash bytea CHECK (octet_length(provider_message_hash) = 32),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    CHECK ((source = 'keyword') = (provider_message_hash IS NOT NULL)),
    FOREIGN KEY (organization_id, business_unit_id) REFERENCES business_units (organization_id, id)
);

CREATE INDEX outreach_opt_out_address
    ON outreach_opt_outs (organization_id, address_kind, address_hash, created_at DESC);
CREATE UNIQUE INDEX outreach_opt_out_keyword
    ON outreach_opt_outs (organization_id, address_kind, address_hash, provider_message_hash)
    WHERE provider_message_hash IS NOT NULL;

CREATE TABLE outreach_candidate_opt_outs (
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    candidate_id uuid PRIMARY KEY,
    outreach_opted_out_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    source text NOT NULL CHECK (source IN ('link', 'keyword', 'provider')),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id)
);

DO $$
DECLARE
    tenant_table text;
BEGIN
    FOREACH tenant_table IN ARRAY ARRAY['outreach_opt_outs', 'outreach_candidate_opt_outs'] LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', tenant_table);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', tenant_table);
        EXECUTE format(
            'CREATE POLICY tenant_isolation ON %I
                 USING (organization_id = (SELECT talvoro_current_organization())
                        OR (SELECT talvoro_system_access()))
                 WITH CHECK (organization_id = (SELECT talvoro_current_organization())
                             OR (SELECT talvoro_system_access()))',
            tenant_table);
    END LOOP;
END
$$;
