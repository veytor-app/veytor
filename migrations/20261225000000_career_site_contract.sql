-- Career site storage (career-site-and-fast-apply §§5.1–5.2, ADR 0014 A7).
ALTER TABLE business_units
    ADD COLUMN career_site_slug text
        CHECK (career_site_slug ~ '^[a-z0-9][a-z0-9-]{1,61}[a-z0-9]$'
               AND career_site_slug <> 'jobs');

CREATE UNIQUE INDEX business_units_career_site_slug_idx
    ON business_units (organization_id, career_site_slug)
    WHERE career_site_slug IS NOT NULL;

ALTER TABLE jobs
    ADD COLUMN department text CHECK (char_length(department) BETWEEN 1 AND 80
                                      AND department !~ '(^[[:space:]]|[[:space:]]$)');

CREATE TABLE career_site_revisions (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    status text NOT NULL CHECK (status IN ('draft', 'published', 'archived')),
    parent_revision_id uuid,
    language text NOT NULL CHECK (language IN ('en-US', 'pt-BR')),
    career_site_schema_json jsonb NOT NULL CHECK (jsonb_typeof(career_site_schema_json) = 'object'),
    prompt_history_json jsonb NOT NULL DEFAULT '[]'
        CHECK (CASE WHEN jsonb_typeof(prompt_history_json) = 'array'
                    THEN jsonb_array_length(prompt_history_json) <= 50 ELSE false END),
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL,
    published_at timestamptz,
    CHECK ((status = 'draft') = (published_at IS NULL)),
    UNIQUE (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id)
        REFERENCES business_units (organization_id, id),
    FOREIGN KEY (organization_id, business_unit_id, parent_revision_id)
        REFERENCES career_site_revisions (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, created_by) REFERENCES users (organization_id, id)
);

CREATE UNIQUE INDEX career_site_revisions_published_idx
    ON career_site_revisions (organization_id, business_unit_id)
    WHERE status = 'published';

CREATE INDEX career_site_revisions_history_idx
    ON career_site_revisions (organization_id, business_unit_id, created_at DESC, id DESC);

ALTER TABLE career_site_revisions ENABLE ROW LEVEL SECURITY;
ALTER TABLE career_site_revisions FORCE ROW LEVEL SECURITY;

CREATE POLICY tenant_isolation ON career_site_revisions
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));

CREATE FUNCTION career_site_revision_preserve_content() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF ROW(NEW.id, NEW.organization_id, NEW.business_unit_id, NEW.parent_revision_id,
           NEW.language, NEW.career_site_schema_json, NEW.prompt_history_json,
           NEW.created_by, NEW.created_at)
       IS DISTINCT FROM
       ROW(OLD.id, OLD.organization_id, OLD.business_unit_id, OLD.parent_revision_id,
           OLD.language, OLD.career_site_schema_json, OLD.prompt_history_json,
           OLD.created_by, OLD.created_at) THEN
        RAISE check_violation USING MESSAGE = 'Career site revision content is immutable';
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER career_site_revision_preserve_content
    BEFORE UPDATE ON career_site_revisions
    FOR EACH ROW EXECUTE FUNCTION career_site_revision_preserve_content();
