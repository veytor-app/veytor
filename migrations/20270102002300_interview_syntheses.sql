-- One current draft per interview. A replacement gets a fresh ID so an old
-- worker cannot publish into the new draft.
CREATE TABLE interview_syntheses (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    interview_id uuid NOT NULL UNIQUE,
    status text NOT NULL CHECK (status IN (
        'pending', 'completed', 'failed', 'skipped_no_consent', 'discarded_consent_changed'
    )),
    template_snapshot jsonb NOT NULL CHECK (jsonb_typeof(template_snapshot) = 'array'),
    items jsonb CHECK (jsonb_typeof(items) = 'array'),
    dropped_items integer NOT NULL DEFAULT 0 CHECK (dropped_items >= 0),
    ai_audit_entry_id uuid,
    model text,
    prompt_version text NOT NULL,
    truncated boolean NOT NULL DEFAULT false,
    requested_by jsonb NOT NULL CHECK (jsonb_typeof(requested_by) = 'object'),
    created_at timestamptz NOT NULL,
    completed_at timestamptz,
    claimed_at timestamptz,
    CHECK ((status = 'completed') = (items IS NOT NULL)),
    CHECK ((status = 'pending') = (completed_at IS NULL)),
    FOREIGN KEY (organization_id, business_unit_id, interview_id)
        REFERENCES interviews (organization_id, business_unit_id, id)
);
ALTER TABLE interview_syntheses ENABLE ROW LEVEL SECURITY;
ALTER TABLE interview_syntheses FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON interview_syntheses
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));
