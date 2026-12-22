-- Blind scorecard storage (pipeline-and-scorecards spec §§5.5–5.6).
CREATE TABLE scorecard_templates (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    stage_id uuid NOT NULL UNIQUE,
    attributes jsonb NOT NULL CHECK (
        CASE WHEN jsonb_typeof(attributes) = 'array'
             THEN jsonb_array_length(attributes) BETWEEN 1 AND 20 ELSE false END
    ),
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    FOREIGN KEY (organization_id, business_unit_id, job_id, stage_id)
        REFERENCES pipeline_stages (organization_id, business_unit_id, job_id, id)
);

CREATE TABLE scorecard_submissions (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    application_id uuid NOT NULL,
    stage_id uuid NOT NULL,
    interviewer_user_id uuid NOT NULL,
    status text NOT NULL CHECK (status IN ('requested', 'submitted')),
    template_snapshot jsonb CHECK (
        CASE WHEN template_snapshot IS NOT NULL
             THEN jsonb_typeof(template_snapshot) = 'array' ELSE true END
    ),
    ratings jsonb CHECK (
        CASE WHEN ratings IS NOT NULL
             THEN jsonb_typeof(ratings) = 'array' ELSE true END
    ),
    recommendation text CHECK (recommendation IN ('strong_no', 'no', 'yes', 'strong_yes')),
    notes text CHECK (char_length(notes) <= 10000),
    requested_by jsonb NOT NULL CHECK (
        jsonb_typeof(requested_by) = 'object'
        AND requested_by = jsonb_build_object('kind', requested_by -> 'kind', 'id', requested_by -> 'id')
        AND (requested_by ->> 'kind' IN ('user', 'api_key')) IS TRUE
        AND (requested_by ->> 'id' ~* '^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$') IS TRUE
    ),
    requested_at timestamptz NOT NULL,
    submitted_at timestamptz,
    CHECK (
        (status = 'requested' AND submitted_at IS NULL AND template_snapshot IS NULL
            AND ratings IS NULL AND recommendation IS NULL AND notes IS NULL)
        OR (status = 'submitted' AND submitted_at IS NOT NULL AND template_snapshot IS NOT NULL
            AND ratings IS NOT NULL AND recommendation IS NOT NULL)
    ),
    UNIQUE (application_id, stage_id, interviewer_user_id),
    FOREIGN KEY (organization_id, business_unit_id, job_id, application_id)
        REFERENCES applications (organization_id, business_unit_id, job_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id, stage_id)
        REFERENCES pipeline_stages (organization_id, business_unit_id, job_id, id),
    FOREIGN KEY (organization_id, interviewer_user_id)
        REFERENCES users (organization_id, id)
);

CREATE INDEX scorecard_submissions_requests_idx
    ON scorecard_submissions (organization_id, business_unit_id, interviewer_user_id, status,
                              requested_at DESC, id DESC);

ALTER TABLE scorecard_templates ENABLE ROW LEVEL SECURITY;
ALTER TABLE scorecard_templates FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON scorecard_templates
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));

ALTER TABLE scorecard_submissions ENABLE ROW LEVEL SECURITY;
ALTER TABLE scorecard_submissions FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON scorecard_submissions
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));
