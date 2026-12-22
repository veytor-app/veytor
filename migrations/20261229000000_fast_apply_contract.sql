-- Fast Apply storage (career-site-and-fast-apply §§5.4–5.7, 5.9–5.12; ADR 0014 A5 and A11).
-- Storage only: the intake, confirmation, erasure and purge that write these rows come later.
-- Every foreign key names the organization, and the unit where the table is unit-owned.

-- A candidate that a confirmation creates is created by itself (§5.4).
ALTER TABLE candidates DROP CONSTRAINT candidates_created_by_check;
ALTER TABLE candidates ADD CONSTRAINT candidates_created_by_check CHECK (
    jsonb_typeof(created_by) = 'object'
    AND (created_by ->> 'kind' IN ('user', 'api_key')
         OR (created_by ->> 'kind' = 'candidate' AND created_by ->> 'id' = id::text))
    AND (created_by ->> 'id') IS NOT NULL);

ALTER TABLE organizations
    ADD COLUMN confirmation_email_daily_ceiling integer NOT NULL DEFAULT 1000
        CHECK (confirmation_email_daily_ceiling BETWEEN 100 AND 100000);

ALTER TABLE privacy_requests
    ADD COLUMN completeness text CHECK (completeness IN ('complete', 'partial')),
    ADD CONSTRAINT privacy_requests_completeness_of_export
        CHECK (completeness IS NULL OR kind = 'export');

-- The ledger stays append-only: only the accepted sources change.
ALTER TABLE privacy_consents DROP CONSTRAINT privacy_consents_source_check;
ALTER TABLE privacy_consents ADD CONSTRAINT privacy_consents_source_check
    CHECK (source IN ('portal', 'staff_recorded', 'application_form'));

ALTER TABLE applications DROP CONSTRAINT applications_source_check;
ALTER TABLE applications
    ADD CONSTRAINT applications_source_check
        CHECK (source IN ('staff', 'talent_rediscovery', 'career_site', 'job_board', 'referral')),
    ADD COLUMN source_detail text CHECK (source_detail ~ '^[a-z0-9_-]{1,40}$'),
    ADD CONSTRAINT applications_source_detail_of_job_board
        CHECK (source_detail IS NULL OR source = 'job_board'),
    ADD COLUMN knockout_flagged boolean NOT NULL DEFAULT false,
    -- The target of the foreign keys that bind a document or a submission to the application's
    -- candidate.
    ADD CONSTRAINT applications_candidate_key
        UNIQUE (organization_id, business_unit_id, candidate_id, id);

ALTER TABLE applications DROP CONSTRAINT applications_created_by_check;
ALTER TABLE applications ADD CONSTRAINT applications_created_by_check CHECK (
    jsonb_typeof(created_by) = 'object'
    AND created_by = jsonb_build_object('kind', created_by -> 'kind', 'id', created_by -> 'id')
    AND (created_by ->> 'id' ~*
         '^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$') IS TRUE
    AND (created_by ->> 'kind' IN ('user', 'api_key')
         OR (created_by ->> 'kind' = 'candidate' AND created_by ->> 'id' = candidate_id::text))
        IS TRUE);

ALTER TABLE stage_transitions DROP CONSTRAINT stage_transitions_moved_by_check;
ALTER TABLE stage_transitions ADD CONSTRAINT stage_transitions_moved_by_check CHECK (
    jsonb_typeof(moved_by) = 'object'
    AND moved_by = jsonb_build_object('kind', moved_by -> 'kind', 'id', moved_by -> 'id')
    AND (moved_by ->> 'kind' IN ('user', 'api_key', 'candidate')) IS TRUE
    AND (moved_by ->> 'id' ~*
         '^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$') IS TRUE);

CREATE TABLE candidate_documents (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    application_id uuid,
    kind text NOT NULL CHECK (kind = 'resume'),
    -- Not unique: an identical resume is a new row over the same object (§5.5).
    object_key text NOT NULL CHECK (char_length(object_key) BETWEEN 1 AND 512),
    content_kind text NOT NULL CHECK (content_kind IN ('pdf', 'docx', 'jpeg', 'png')),
    size_bytes bigint NOT NULL CHECK (size_bytes BETWEEN 1 AND 10485760),
    sha256 text NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    file_name text CHECK (char_length(file_name) <= 255),
    created_at timestamptz NOT NULL,
    UNIQUE (organization_id, business_unit_id, candidate_id, id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id, application_id)
        REFERENCES applications (organization_id, business_unit_id, candidate_id, id)
);

CREATE INDEX candidate_documents_candidate_idx
    ON candidate_documents (organization_id, business_unit_id, candidate_id, created_at DESC, id DESC);

CREATE TABLE application_submissions (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    candidate_id uuid,
    application_id uuid,
    document_id uuid UNIQUE,
    kind text CHECK (kind IN ('initial', 'resubmission')),
    reference text NOT NULL CHECK (reference ~ '^[0-9A-HJKMNP-TV-Z]{8}$'),
    contact_key_kind text NOT NULL CHECK (contact_key_kind IN ('email', 'phone')),
    contact_key_digest bytea NOT NULL CHECK (octet_length(contact_key_digest) = 32),
    submitted_contact jsonb NOT NULL CHECK (jsonb_typeof(submitted_contact) = 'object'),
    tax_id_kind text CHECK (tax_id_kind ~ '^[a-z][a-z0-9_]{0,31}$'),
    tax_id_digest bytea CHECK (octet_length(tax_id_digest) = 32),
    upload jsonb NOT NULL CHECK (jsonb_typeof(upload) = 'object'),
    confirmation_token_sha256 text CHECK (confirmation_token_sha256 ~ '^[0-9a-f]{64}$'),
    knockout_answers jsonb NOT NULL CHECK (jsonb_typeof(knockout_answers) = 'array'),
    knockout_flagged boolean NOT NULL,
    privacy_notice jsonb NOT NULL CHECK (jsonb_typeof(privacy_notice) = 'object'),
    form_revision text NOT NULL CHECK (char_length(form_revision) BETWEEN 1 AND 128),
    source text NOT NULL CHECK (source IN ('career_site', 'job_board', 'referral')),
    source_detail text CHECK (source_detail ~ '^[a-z0-9_-]{1,40}$'),
    identity_mismatch text[] NOT NULL DEFAULT '{}'
        CHECK (identity_mismatch <@ ARRAY['full_name', 'email', 'phone', 'linkedin_url', 'tax_id']),
    pending_consents jsonb NOT NULL CHECK (jsonb_typeof(pending_consents) = 'array'),
    confirmed_at timestamptz,
    confirmed_via text CHECK (confirmed_via IN ('email_link', 'phone_code')),
    created_at timestamptz NOT NULL,
    CHECK ((tax_id_kind IS NULL) = (tax_id_digest IS NULL)),
    CHECK ((contact_key_kind = 'phone') = (confirmation_token_sha256 IS NOT NULL)),
    CHECK (source_detail IS NULL OR source = 'job_board'),
    -- A confirmation sets all of these together; before it, the submission has no candidate.
    CHECK (num_nulls(confirmed_at, confirmed_via, kind, candidate_id, application_id, document_id)
           IN (0, 6)),
    CHECK (confirmed_at IS NULL OR pending_consents = '[]'),
    CHECK (confirmed_at IS NOT NULL OR identity_mismatch = '{}'),
    UNIQUE (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id)
        REFERENCES jobs (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id),
    -- The application is of this job and of this candidate.
    FOREIGN KEY (organization_id, business_unit_id, job_id, application_id)
        REFERENCES applications (organization_id, business_unit_id, job_id, id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id, application_id)
        REFERENCES applications (organization_id, business_unit_id, candidate_id, id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id, document_id)
        REFERENCES candidate_documents (organization_id, business_unit_id, candidate_id, id)
);

-- The unconfirmed submissions of one proven key, and those the purge has to delete.
CREATE INDEX application_submissions_unconfirmed_key_idx
    ON application_submissions (organization_id, contact_key_digest, created_at DESC)
    WHERE confirmed_at IS NULL;
CREATE INDEX application_submissions_unconfirmed_age_idx
    ON application_submissions (organization_id, created_at) WHERE confirmed_at IS NULL;
CREATE INDEX application_submissions_candidate_idx
    ON application_submissions (organization_id, business_unit_id, candidate_id)
    WHERE candidate_id IS NOT NULL;
CREATE INDEX application_submissions_application_idx
    ON application_submissions (organization_id, business_unit_id, application_id, created_at)
    WHERE application_id IS NOT NULL;

-- A confirmation link names a submission and no candidate (§5.9).
ALTER TABLE portal_links
    ADD COLUMN kind text NOT NULL DEFAULT 'sign_in'
        CHECK (kind IN ('sign_in', 'application_confirmation')),
    ADD COLUMN application_submission_id uuid,
    ALTER COLUMN candidate_id DROP NOT NULL,
    ADD CONSTRAINT portal_links_subject_of_kind CHECK (
        (kind = 'sign_in' AND candidate_id IS NOT NULL AND application_submission_id IS NULL)
        OR (kind = 'application_confirmation' AND candidate_id IS NULL
            AND application_submission_id IS NOT NULL AND proof_kind = 'email')),
    ADD FOREIGN KEY (organization_id, business_unit_id, application_submission_id)
        REFERENCES application_submissions (organization_id, business_unit_id, id);

CREATE INDEX portal_links_submission_idx
    ON portal_links (organization_id, application_submission_id)
    WHERE application_submission_id IS NOT NULL;

CREATE TABLE application_confirmation_sessions (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    application_submission_id uuid NOT NULL,
    proof_kind text NOT NULL CHECK (proof_kind = 'email'),
    proof_key_digest bytea NOT NULL CHECK (octet_length(proof_key_digest) = 32),
    evidence_message_id text NOT NULL
        CHECK (evidence_message_id ~ '^[A-Za-z0-9._-]{1,128}@[A-Za-z0-9.-]{1,253}$'),
    token_sha256 bytea NOT NULL UNIQUE CHECK (octet_length(token_sha256) = 32),
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    -- Set by applicant sign-out.
    revoked_at timestamptz,
    CHECK (expires_at > created_at AND expires_at <= created_at + interval '30 minutes'),
    FOREIGN KEY (organization_id, business_unit_id, application_submission_id)
        REFERENCES application_submissions (organization_id, business_unit_id, id)
);

CREATE INDEX application_confirmation_sessions_submission_idx
    ON application_confirmation_sessions (organization_id, application_submission_id);
CREATE INDEX application_confirmation_sessions_expiry_idx
    ON application_confirmation_sessions (expires_at);

CREATE TABLE job_intake_drops (
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    reason text NOT NULL CHECK (reason IN ('limit', 'cap', 'expired')),
    dropped_count bigint NOT NULL CHECK (dropped_count > 0),
    last_dropped_at timestamptz NOT NULL,
    PRIMARY KEY (job_id, reason),
    FOREIGN KEY (organization_id, business_unit_id, job_id)
        REFERENCES jobs (organization_id, business_unit_id, id)
);

CREATE TABLE upload_orphans (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    object_key text NOT NULL UNIQUE CHECK (char_length(object_key) BETWEEN 1 AND 512),
    created_at timestamptz NOT NULL,
    FOREIGN KEY (organization_id, business_unit_id)
        REFERENCES business_units (organization_id, id)
);

CREATE INDEX upload_orphans_age_idx ON upload_orphans (organization_id, created_at);

DO $$
DECLARE
    table_name text;
BEGIN
    FOREACH table_name IN ARRAY ARRAY['candidate_documents', 'application_submissions',
        'application_confirmation_sessions', 'job_intake_drops', 'upload_orphans']
    LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', table_name);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', table_name);
        EXECUTE format(
            'CREATE POLICY tenant_isolation ON %I
                 USING (organization_id = (SELECT talvoro_current_organization())
                        OR (SELECT talvoro_system_access()))
                 WITH CHECK (organization_id = (SELECT talvoro_current_organization())
                        OR (SELECT talvoro_system_access()))', table_name);
    END LOOP;
END
$$;
