-- Gate decision proposals (docs/specs/mcp-server-and-webhooks.md §5.5, §6.3a).
--
-- A proposal records a decision that a person still has to confirm in their own session. It never
-- decides anything. It leaves `pending` once (`closed_at`) and is deleted 30 days later; a
-- proposal nobody touched leaves `pending` when it expires.

CREATE TABLE mcp_gate_proposals (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid NOT NULL,
    user_id uuid NOT NULL,
    -- The MCP key that carried the proposal; NULL for a playground session call.
    via_api_key_id uuid,
    gate text NOT NULL CHECK (gate IN ('job_approval', 'shortlist', 'offer_approval')),
    subject_id uuid NOT NULL,
    binding jsonb NOT NULL CHECK (jsonb_typeof(binding) = 'object'),
    decision text NOT NULL
        CHECK (decision IN ('approve', 'reject', 'approve_final_interview', 'reject_finalist')),
    -- Untrusted text: never logged.
    comment text,
    status text NOT NULL
        CHECK (status IN ('pending', 'confirmed', 'superseded', 'expired', 'cancelled')),
    expires_at timestamptz NOT NULL,
    created_at timestamptz NOT NULL,
    confirmed_at timestamptz,
    closed_at timestamptz,
    CHECK (expires_at = created_at + interval '1 hour'),
    CHECK ((status = 'pending') = (closed_at IS NULL)),
    CHECK ((status = 'confirmed') = (confirmed_at IS NOT NULL)),
    FOREIGN KEY (organization_id, business_unit_id)
        REFERENCES business_units (organization_id, id),
    FOREIGN KEY (organization_id, user_id) REFERENCES users (organization_id, id),
    FOREIGN KEY (organization_id, via_api_key_id) REFERENCES api_keys (organization_id, id)
);

CREATE UNIQUE INDEX mcp_gate_proposals_pending_idx
    ON mcp_gate_proposals (user_id, gate, subject_id) WHERE status = 'pending';
CREATE INDEX mcp_gate_proposals_user_idx
    ON mcp_gate_proposals (organization_id, user_id, created_at DESC, id DESC);
CREATE INDEX mcp_gate_proposals_key_idx
    ON mcp_gate_proposals (via_api_key_id) WHERE status = 'pending';
CREATE INDEX mcp_gate_proposals_age_idx
    ON mcp_gate_proposals (organization_id, (COALESCE(closed_at, expires_at)));

ALTER TABLE mcp_gate_proposals ENABLE ROW LEVEL SECURITY;
ALTER TABLE mcp_gate_proposals FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON mcp_gate_proposals
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));
