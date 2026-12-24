-- One row per finalized provider call (ADR 0016 A3): whichever branch ends a call claims its key
-- in the transaction that writes the result and the single outcome. IDs and a closed purpose with
-- an attempt number only, so no candidate data; `ai_audit_entry_id` names the AI audit row of a
-- stored result.
CREATE TABLE ai_call_finalizations (
    organization_id uuid NOT NULL REFERENCES organizations (id),
    subject_kind text NOT NULL CHECK (subject_kind IN ('resume_parse', 'application')),
    subject_id uuid NOT NULL,
    call_attempt_key text NOT NULL CHECK (char_length(call_attempt_key) BETWEEN 1 AND 128),
    ai_audit_entry_id uuid,
    created_at timestamptz NOT NULL,
    PRIMARY KEY (organization_id, subject_kind, subject_id, call_attempt_key)
);

ALTER TABLE ai_call_finalizations ENABLE ROW LEVEL SECURITY;
ALTER TABLE ai_call_finalizations FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON ai_call_finalizations
    USING (organization_id = (SELECT talvoro_current_organization())
           OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization())
           OR (SELECT talvoro_system_access()));
