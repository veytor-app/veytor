-- Signed webhooks (docs/specs/mcp-server-and-webhooks.md §5.2 to §5.4; ADR 0020 B3 to B5).
--
-- An endpoint is where an organization receives events. An event row is the outbox entry of one
-- gate change, written in the transaction that commits it, and a delivery is that event for one
-- endpoint. `data` holds IDs, statuses, and counts only. The signing secret is stored encrypted.
--
-- Row-level security is enabled and forced with the `tenant_isolation` policy, and composite
-- foreign keys keep every reference inside one organization.

CREATE TABLE webhook_endpoints (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    url text NOT NULL CHECK (char_length(url) BETWEEN 1 AND 2048),
    description text CHECK (char_length(description) <= 200),
    events text[] NOT NULL CHECK (
        cardinality(events) >= 1
        AND events <@ ARRAY['job.approval_requested', 'shortlist.ready_for_review',
                            'offer.approval_requested']::text[]
    ),
    enabled boolean NOT NULL DEFAULT true,
    secret_ciphertext bytea NOT NULL,
    secret_rotated_at timestamptz NOT NULL,
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL,
    updated_by uuid NOT NULL,
    updated_at timestamptz NOT NULL,
    UNIQUE (organization_id, id),
    FOREIGN KEY (organization_id, created_by) REFERENCES users (organization_id, id),
    FOREIGN KEY (organization_id, updated_by) REFERENCES users (organization_id, id)
);

CREATE TABLE webhook_events (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid,
    type text NOT NULL CHECK (type IN ('job.approval_requested', 'shortlist.ready_for_review',
                                       'offer.approval_requested', 'webhook.test')),
    data jsonb NOT NULL CHECK (jsonb_typeof(data) = 'object'),
    created_at timestamptz NOT NULL,
    CHECK ((business_unit_id IS NULL) = (type = 'webhook.test')),
    UNIQUE (organization_id, id),
    FOREIGN KEY (organization_id, business_unit_id) REFERENCES business_units (organization_id, id)
);

-- The daily sweep deletes by age.
CREATE INDEX webhook_events_organization_created_idx
    ON webhook_events (organization_id, created_at);

CREATE TABLE webhook_deliveries (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    endpoint_id uuid NOT NULL,
    event_id uuid NOT NULL,
    status text NOT NULL CHECK (status IN ('pending', 'succeeded', 'failed', 'cancelled')),
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts BETWEEN 0 AND 8),
    next_attempt_at timestamptz,
    last_status_code integer CHECK (last_status_code BETWEEN 100 AND 999),
    last_error text CHECK (last_error IN ('timeout', 'connect', 'dns', 'blocked_address', 'tls',
                                          'redirect', 'http_status')),
    redelivery_of uuid,
    claim_token uuid,
    claimed_until timestamptz,
    created_at timestamptz NOT NULL,
    last_attempt_at timestamptz,
    succeeded_at timestamptz,
    CHECK ((next_attempt_at IS NOT NULL) = (status = 'pending')),
    CHECK ((claim_token IS NULL) = (claimed_until IS NULL)),
    CHECK (claim_token IS NULL OR status = 'pending'),
    UNIQUE (organization_id, id),
    FOREIGN KEY (organization_id, endpoint_id)
        REFERENCES webhook_endpoints (organization_id, id) ON DELETE CASCADE,
    FOREIGN KEY (organization_id, event_id)
        REFERENCES webhook_events (organization_id, id) ON DELETE CASCADE,
    FOREIGN KEY (organization_id, redelivery_of)
        REFERENCES webhook_deliveries (organization_id, id) ON DELETE CASCADE
);

CREATE INDEX webhook_deliveries_endpoint_created_idx
    ON webhook_deliveries (organization_id, endpoint_id, created_at DESC, id DESC);
CREATE INDEX webhook_deliveries_event_idx ON webhook_deliveries (organization_id, event_id);
CREATE INDEX webhook_deliveries_due_idx
    ON webhook_deliveries (organization_id, next_attempt_at) WHERE status = 'pending';

ALTER TABLE webhook_endpoints ENABLE ROW LEVEL SECURITY;
ALTER TABLE webhook_endpoints FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON webhook_endpoints
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));

ALTER TABLE webhook_events ENABLE ROW LEVEL SECURITY;
ALTER TABLE webhook_events FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON webhook_events
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));

ALTER TABLE webhook_deliveries ENABLE ROW LEVEL SECURITY;
ALTER TABLE webhook_deliveries FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON webhook_deliveries
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));
