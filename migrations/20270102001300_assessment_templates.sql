-- Assessment templates and a job's ideal DISC profile (assessments spec §5.1, §5.3).

CREATE TABLE assessment_templates (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('questionnaire', 'technical', 'disc')),
    title text NOT NULL CHECK (char_length(title) BETWEEN 1 AND 120),
    language text NOT NULL CHECK (language IN ('en-US', 'pt-BR')),
    instructions text NOT NULL CHECK (char_length(instructions) <= 5000),
    time_limit_minutes smallint CHECK (time_limit_minutes BETWEEN 1 AND 240),
    instrument text CHECK (instrument IN ('talvoro-disc-v1')),
    -- [ { id, type, prompt, options, points, knockout } ]; the application checks the rules of
    -- each question (§5.1.1).
    questions jsonb NOT NULL,
    archived_at timestamptz,
    created_by jsonb NOT NULL,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    CHECK ((kind = 'disc') = (instrument IS NOT NULL)),
    CHECK (CASE WHEN jsonb_typeof(questions) <> 'array' THEN false
                WHEN kind = 'disc' THEN jsonb_array_length(questions) = 0
                ELSE jsonb_array_length(questions) BETWEEN 1 AND 100 END),
    CHECK (kind <> 'technical' OR time_limit_minutes IS NOT NULL),
    -- The target of a submission's composite foreign key.
    UNIQUE (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id)
        REFERENCES business_units (organization_id, id)
);

CREATE INDEX assessment_templates_list_idx
    ON assessment_templates (organization_id, business_unit_id, created_at DESC, id DESC);

CREATE FUNCTION talvoro_assessment_templates_fixed_columns() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF NEW.organization_id <> OLD.organization_id
       OR NEW.business_unit_id <> OLD.business_unit_id
       OR NEW.kind <> OLD.kind THEN
        RAISE EXCEPTION 'a template''s unit and kind are fixed after creation'
            USING ERRCODE = 'integrity_constraint_violation';
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER assessment_templates_fixed_columns
    BEFORE UPDATE ON assessment_templates
    FOR EACH ROW EXECUTE FUNCTION talvoro_assessment_templates_fixed_columns();

ALTER TABLE assessment_templates ENABLE ROW LEVEL SECURITY;
ALTER TABLE assessment_templates FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON assessment_templates
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));

-- { d, i, s, c } in hundredths of a percent that sum to 10,000.
ALTER TABLE jobs ADD COLUMN ideal_disc_vector jsonb
    CONSTRAINT jobs_ideal_disc_vector_check CHECK (
        ideal_disc_vector IS NULL
        OR coalesce(
            jsonb_typeof(ideal_disc_vector) = 'object'
            AND ideal_disc_vector - ARRAY['d', 'i', 's', 'c'] = '{}'::jsonb
            AND jsonb_typeof(ideal_disc_vector -> 'd') = 'number'
            AND jsonb_typeof(ideal_disc_vector -> 'i') = 'number'
            AND jsonb_typeof(ideal_disc_vector -> 's') = 'number'
            AND jsonb_typeof(ideal_disc_vector -> 'c') = 'number'
            AND (ideal_disc_vector ->> 'd')::int BETWEEN 0 AND 10000
            AND (ideal_disc_vector ->> 'i')::int BETWEEN 0 AND 10000
            AND (ideal_disc_vector ->> 's')::int BETWEEN 0 AND 10000
            AND (ideal_disc_vector ->> 'c')::int BETWEEN 0 AND 10000
            AND (ideal_disc_vector ->> 'd')::int + (ideal_disc_vector ->> 'i')::int
                + (ideal_disc_vector ->> 's')::int + (ideal_disc_vector ->> 'c')::int = 10000,
            false)
    );
