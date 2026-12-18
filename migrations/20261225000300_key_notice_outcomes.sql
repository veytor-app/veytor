-- Recover the audit outcome of a contact-key notice. The recipient and message live only
-- in the API process. A sweeper can settle the audit row but cannot send an email.
CREATE TABLE key_notice_outcomes (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    key_kind text NOT NULL CHECK (key_kind IN ('email', 'phone')),
    actor_kind text NOT NULL CHECK (actor_kind IN ('user', 'api_key')),
    actor_id uuid NOT NULL,
    trace_id uuid,
    state text NOT NULL CHECK (state IN ('pending', 'sending', 'sent', 'failed', 'unknown')),
    -- The expiry of an unfinished outcome, or the time the sender reported a result.
    at timestamptz NOT NULL,
    FOREIGN KEY (organization_id, business_unit_id, candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id) ON DELETE CASCADE
);

CREATE INDEX key_notice_outcomes_due ON key_notice_outcomes (organization_id, at, id);

ALTER TABLE key_notice_outcomes ENABLE ROW LEVEL SECURITY;
ALTER TABLE key_notice_outcomes FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON key_notice_outcomes
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));
