-- Outbound sourcing, S1. Notice evidence belongs to the delivery path.
CREATE FUNCTION outreach_skills_valid(skills text[]) RETURNS boolean
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE
RETURN cardinality(skills) <= 20
    AND coalesce(array_ndims(skills), 1) = 1
    AND (SELECT count(DISTINCT lower(skill)) FROM unnest(skills) AS skill
         WHERE char_length(skill) BETWEEN 1 AND 60 AND skill = btrim(skill)) = cardinality(skills);

CREATE TABLE candidate_sourcing_profiles (
    candidate_id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    headline text CHECK (char_length(headline) BETWEEN 1 AND 200),
    current_title text CHECK (char_length(current_title) BETWEEN 1 AND 120),
    current_company text CHECK (char_length(current_company) BETWEEN 1 AND 120),
    skills text[] NOT NULL DEFAULT '{}' CHECK (outreach_skills_valid(skills)),
    profile_url text CHECK (char_length(profile_url) <= 500 AND profile_url ~ '^https://[^/[:space:]]'),
    timezone text CHECK (timezone <> ''),
    source_label text CHECK (source_label ~ '^[a-z0-9_-]{1,40}$'),
    lawful_basis jsonb CHECK (lawful_basis IS NULL OR (jsonb_typeof(lawful_basis) = 'object'
        AND lawful_basis ->> 'basis' IN ('legitimate_interest', 'not_required')) IS TRUE),
    privacy_notice_due_at timestamptz,
    privacy_notice_given_at timestamptz,
    privacy_notice_via text CHECK (privacy_notice_via IN
        ('outreach_email', 'outreach_sms', 'notice_email', 'notice_phone', 'recorded')),
    privacy_notice_version integer CHECK (privacy_notice_version > 0),
    privacy_notice_message_id uuid,
    privacy_notice_address_kind text CHECK (privacy_notice_address_kind IN ('email', 'phone')),
    privacy_notice_address_hash bytea CHECK (octet_length(privacy_notice_address_hash) = 32),
    privacy_notice_backstop jsonb CHECK (jsonb_typeof(privacy_notice_backstop) = 'object'),
    updated_by jsonb NOT NULL CHECK (jsonb_typeof(updated_by) = 'object'),
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    CHECK ((privacy_notice_given_at IS NULL) = (privacy_notice_via IS NULL)),
    CHECK ((privacy_notice_given_at IS NULL) = (privacy_notice_version IS NULL)),
    CHECK ((privacy_notice_message_id IS NOT NULL) =
        coalesce(privacy_notice_via IN ('outreach_email', 'outreach_sms'), false)),
    CHECK (privacy_notice_address_kind IS NOT DISTINCT FROM CASE privacy_notice_via
        WHEN 'outreach_email' THEN 'email'
        WHEN 'notice_email' THEN 'email'
        WHEN 'outreach_sms' THEN 'phone'
        WHEN 'notice_phone' THEN 'phone'
    END),
    CHECK ((privacy_notice_address_kind IS NULL) = (privacy_notice_address_hash IS NULL)),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id)
);

CREATE INDEX sourcing_profiles_pending_notice
    ON candidate_sourcing_profiles (organization_id, privacy_notice_due_at, candidate_id)
    WHERE privacy_notice_given_at IS NULL AND privacy_notice_due_at IS NOT NULL;

CREATE INDEX outreach_import_quota
    ON audit_logs (organization_id, actor, occurred_at DESC)
    WHERE action = 'outreach.profile_imported';

CREATE TABLE job_prospects (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    status text NOT NULL CHECK (status IN ('sourced', 'added', 'dismissed')),
    application_id uuid,
    created_by jsonb NOT NULL CHECK (jsonb_typeof(created_by) = 'object'),
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    CHECK ((status = 'added') = (application_id IS NOT NULL)),
    UNIQUE (job_id, candidate_id),
    UNIQUE (organization_id, business_unit_id, job_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id)
        REFERENCES jobs (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id, application_id)
        REFERENCES applications (organization_id, business_unit_id, job_id, id)
);

CREATE INDEX job_prospects_list
    ON job_prospects (organization_id, business_unit_id, job_id, created_at DESC, id DESC);
CREATE INDEX job_prospects_candidate
    ON job_prospects (organization_id, business_unit_id, candidate_id);

CREATE FUNCTION outreach_steps_valid(steps jsonb) RETURNS boolean
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE
RETURN CASE WHEN jsonb_typeof(steps) <> 'array' THEN false ELSE
    jsonb_array_length(steps) BETWEEN 1 AND 5 AND (
        SELECT bool_and((
            jsonb_typeof(step) = 'object'
            AND step ->> 'id' ~* '^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$'
            AND jsonb_typeof(step -> 'wait_days') = 'number'
            AND CASE WHEN position = 1 THEN step ->> 'wait_days' = '0'
                ELSE step ->> 'wait_days' ~ '^([1-9]|[12][0-9]|30)$' END
            AND CASE step ->> 'channel'
                WHEN 'email' THEN jsonb_typeof(step -> 'subject') = 'string'
                    AND char_length(step ->> 'subject') BETWEEN 1 AND 200
                    AND jsonb_typeof(step -> 'body') = 'string'
                    AND char_length(step ->> 'body') BETWEEN 1 AND 5000
                    AND step ->> 'whatsapp_template' IS NULL
                WHEN 'sms' THEN step ->> 'subject' IS NULL
                    AND jsonb_typeof(step -> 'body') = 'string'
                    AND char_length(step ->> 'body') BETWEEN 1 AND 1000
                    AND step ->> 'whatsapp_template' IS NULL
                WHEN 'whatsapp' THEN step ->> 'subject' IS NULL AND step ->> 'body' IS NULL
                    AND jsonb_typeof(step -> 'whatsapp_template') = 'object'
                    AND jsonb_typeof(step -> 'whatsapp_template' -> 'name') = 'string'
                    AND btrim(step -> 'whatsapp_template' ->> 'name') <> ''
                    AND jsonb_typeof(step -> 'whatsapp_template' -> 'language') = 'string'
                    AND btrim(step -> 'whatsapp_template' ->> 'language') <> ''
                    AND jsonb_typeof(step -> 'whatsapp_template' -> 'parameters') = 'array'
                    AND NOT jsonb_path_exists(step, '$.whatsapp_template.parameters[*] ? (@.type() != "string")')
                    AND (step -> 'whatsapp_template') - ARRAY['name','language','parameters'] = '{}'::jsonb
                ELSE false END
        ) IS TRUE) AND count(DISTINCT lower(step ->> 'id')) = count(*)
        FROM jsonb_array_elements(steps) WITH ORDINALITY AS entries(step, position)
    ) END;

CREATE TABLE outreach_sequences (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 120),
    locale text NOT NULL CHECK (locale IN ('en-US', 'pt-BR')),
    status text NOT NULL CHECK (status IN ('draft', 'active', 'archived')),
    steps jsonb NOT NULL CHECK (outreach_steps_valid(steps)),
    findings jsonb NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(findings) = 'array'),
    created_by jsonb NOT NULL CHECK (jsonb_typeof(created_by) = 'object'),
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    UNIQUE (organization_id, business_unit_id, job_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id)
        REFERENCES jobs (organization_id, business_unit_id, id)
);

CREATE TABLE outreach_link_key_revocations (
    organization_id uuid NOT NULL REFERENCES organizations (id),
    key_id text NOT NULL CHECK (key_id <> ''),
    revoked_at timestamptz NOT NULL,
    PRIMARY KEY (organization_id, key_id)
);

DO $$
DECLARE
    tenant_table text;
BEGIN
    FOREACH tenant_table IN ARRAY ARRAY[
        'candidate_sourcing_profiles', 'job_prospects', 'outreach_sequences',
        'outreach_link_key_revocations'
    ] LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', tenant_table);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', tenant_table);
        EXECUTE format(
            'CREATE POLICY tenant_isolation ON %I
                 USING (organization_id = (SELECT talvoro_current_organization())
                        OR (SELECT talvoro_system_access()))
                 WITH CHECK (organization_id = (SELECT talvoro_current_organization())
                             OR (SELECT talvoro_system_access()))',
            tenant_table);
    END LOOP;
END
$$;
