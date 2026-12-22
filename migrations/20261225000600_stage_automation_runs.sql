-- One run per email, bound to the application and tenant of its transition.
ALTER TABLE stage_transitions ADD UNIQUE (organization_id, business_unit_id, application_id, id);

CREATE TABLE stage_automation_runs (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    application_id uuid NOT NULL,
    transition_id uuid NOT NULL,
    automation_id uuid NOT NULL,
    recipient_user_id uuid,
    automation_json jsonb NOT NULL,
    status text NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'sending', 'sent', 'skipped', 'failed')),
    claimed_until timestamptz,
    claim_token uuid,
    outcome_code text,
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts BETWEEN 0 AND 5),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    completed_at timestamptz,
    FOREIGN KEY (organization_id, business_unit_id, application_id, transition_id)
        REFERENCES stage_transitions (organization_id, business_unit_id, application_id, id),
    UNIQUE NULLS NOT DISTINCT (transition_id, automation_id, recipient_user_id),
    CHECK (((automation_json ->> 'type' = 'send_candidate_email' AND recipient_user_id IS NULL)
        OR (automation_json ->> 'type' = 'notify_users' AND recipient_user_id IS NOT NULL)) IS TRUE),
    CHECK ((status = 'sending') = (claimed_until IS NOT NULL)),
    CHECK ((status = 'sending') = (claim_token IS NOT NULL)),
    CHECK ((status IN ('sent', 'skipped', 'failed')) = (completed_at IS NOT NULL)),
    CHECK (CASE status
        WHEN 'skipped' THEN (outcome_code IN ('stage_left', 'candidate_erased', 'no_email', 'no_recipient')) IS TRUE
        WHEN 'failed' THEN (outcome_code = 'send_failed') IS TRUE
        ELSE outcome_code IS NULL END)
);

CREATE INDEX stage_automation_runs_transition_idx
    ON stage_automation_runs (organization_id, transition_id);
CREATE INDEX stage_automation_runs_application_idx
    ON stage_automation_runs (organization_id, business_unit_id, application_id);
CREATE INDEX stage_automation_runs_recovery_idx
    ON stage_automation_runs (organization_id, created_at)
    WHERE status IN ('pending', 'sending');

ALTER TABLE stage_automation_runs ENABLE ROW LEVEL SECURITY;
ALTER TABLE stage_automation_runs FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON stage_automation_runs
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));
