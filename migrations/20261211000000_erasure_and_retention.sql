-- Erasure and the retention sweeper (consent and privacy spec §5.2, §5.7.1, §7.6, §7.8;
-- ADR 0004 §7).

-- A unit's own retention after last activity, in days. Null means the Country Pack default. The
-- API keeps it inside the unit's effective bounds; this only refuses nonsense.
ALTER TABLE business_units
    ADD COLUMN retention_days integer CHECK (retention_days BETWEEN 1 AND 36500);

-- The sweeper erases a candidate whose retention ended with an erasure request of its own, so
-- every anonymization has one receipt whoever started it.
ALTER TABLE privacy_requests DROP CONSTRAINT privacy_requests_requested_by_check;
ALTER TABLE privacy_requests ADD CONSTRAINT privacy_requests_requested_by_check
    CHECK (requested_by IN ('candidate', 'staff', 'system'));

-- One erasure request per candidate: a second erasure returns the first one's receipt.
CREATE UNIQUE INDEX privacy_requests_one_erasure_idx
    ON privacy_requests (organization_id, candidate_id) WHERE kind = 'erasure';
-- The target of the outbox's foreign key.
ALTER TABLE privacy_requests ADD UNIQUE (organization_id, id);

-- What the sweeper looks for (ADR 0004 §7): scheduled erasures, candidates past their retention,
-- and grants with an expiry.
CREATE INDEX privacy_requests_scheduled_idx
    ON privacy_requests (organization_id, execute_after) WHERE status = 'scheduled';
CREATE INDEX candidates_retention_due_idx
    ON candidates (organization_id, retention_until) WHERE anonymized_at IS NULL;
CREATE INDEX privacy_consents_grant_expiry_idx
    ON privacy_consents (organization_id, expires_at)
    WHERE action = 'granted' AND expires_at IS NOT NULL;

-- The erasure outbox (§5.7.1): one row per stored object an erasure must delete, written in the
-- erasure's transaction and deleted once the object is gone. Object keys hold no personal data.
CREATE TABLE object_deletions (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    erasure_request_id uuid NOT NULL,
    object_key text NOT NULL CHECK (char_length(object_key) BETWEEN 1 AND 512),
    created_at timestamptz NOT NULL,
    FOREIGN KEY (organization_id, erasure_request_id)
        REFERENCES privacy_requests (organization_id, id),
    UNIQUE (organization_id, erasure_request_id, object_key)
);

CREATE INDEX object_deletions_age_idx ON object_deletions (organization_id, created_at);

ALTER TABLE object_deletions ENABLE ROW LEVEL SECURITY;
ALTER TABLE object_deletions FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON object_deletions
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));
