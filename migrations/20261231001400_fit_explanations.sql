-- The stored explanation of an application's fit (resume-parsing-matching-and-explainability
-- §§5.6, 5.7). Storage only: the job that writes it and the routes that read it come later.

ALTER TABLE jobs
    ADD COLUMN candidate_explanation_visible boolean NOT NULL DEFAULT false;

CREATE TABLE fit_explanations (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    job_id uuid NOT NULL,
    application_id uuid NOT NULL,
    input_hash bytea NOT NULL CHECK (octet_length(input_hash) = 32),
    resume_parse_id uuid NOT NULL,
    status text NOT NULL CHECK (status IN ('pending', 'succeeded', 'failed')),
    -- Candidate PII: statements and quotes.
    items jsonb NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(items) = 'array'),
    downgraded_count integer NOT NULL DEFAULT 0 CHECK (downgraded_count >= 0),
    consent_grant_id uuid,
    failure_code text CHECK (char_length(failure_code) BETWEEN 1 AND 64),
    ai_audit_entry_id uuid,
    created_at timestamptz NOT NULL,
    completed_at timestamptz,
    CHECK (status <> 'succeeded' OR (consent_grant_id IS NOT NULL
        AND ai_audit_entry_id IS NOT NULL AND completed_at IS NOT NULL)),
    -- Only what a grant covers holds content, so the purge by grant removes all of it.
    CHECK (status = 'succeeded' OR items = '[]'),
    CHECK ((status = 'failed') = (failure_code IS NOT NULL)),
    UNIQUE (organization_id, candidate_id, job_id, input_hash),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id, application_id)
        REFERENCES applications (organization_id, business_unit_id, candidate_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id, application_id)
        REFERENCES applications (organization_id, business_unit_id, job_id, id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id, resume_parse_id)
        REFERENCES resume_parses (organization_id, business_unit_id, candidate_id, id)
);

CREATE INDEX fit_explanations_application_idx
    ON fit_explanations (organization_id, application_id);
CREATE INDEX fit_explanations_candidate_idx
    ON fit_explanations (organization_id, business_unit_id, candidate_id);

ALTER TABLE fit_explanations ENABLE ROW LEVEL SECURITY;
ALTER TABLE fit_explanations FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON fit_explanations
    USING (organization_id = (SELECT talvoro_current_organization())
           OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization())
           OR (SELECT talvoro_system_access()));
