-- Resume parsing and match scoring storage (resume-parsing-matching-and-explainability §§5.1–5.6;
-- ADR 0016 A4 and A5; ADR 0011 section 5). Storage only: the jobs and routes that write these
-- rows come later. Every foreign key names the organization and the business unit.

-- Every document stored before this migration came through Fast Apply, and the Fast Apply writer
-- names no channel, so both columns keep a default. The file digest is derived from `sha256`, so
-- every channel has it at insert and no writer can set another.
ALTER TABLE candidate_documents
    ADD COLUMN channel text NOT NULL DEFAULT 'fast_apply'
        CHECK (channel IN ('staff_upload', 'api_upload', 'fast_apply', 'inbound_email')),
    ADD COLUMN review_status text NOT NULL DEFAULT 'accepted'
        CHECK (review_status IN ('accepted', 'pending_review')),
    ADD COLUMN sender_key_digest bytea CHECK (octet_length(sender_key_digest) = 32),
    ADD COLUMN content_sha256 bytea NOT NULL GENERATED ALWAYS AS (decode(sha256, 'hex')) STORED,
    ADD CONSTRAINT candidate_documents_sender_of_inbound_email
        CHECK ((channel = 'inbound_email') = (sender_key_digest IS NOT NULL));

CREATE INDEX candidate_documents_content_idx
    ON candidate_documents (organization_id, content_sha256);

ALTER TABLE applications
    ADD COLUMN resume_document_id uuid,
    ADD CONSTRAINT applications_resume_document_of_candidate
        FOREIGN KEY (organization_id, business_unit_id, candidate_id, resume_document_id)
        REFERENCES candidate_documents (organization_id, business_unit_id, candidate_id, id);

ALTER TABLE jobs
    ADD COLUMN match_settings jsonb NOT NULL DEFAULT
        '{"weights": {"overall_skill": 40, "recent_skill": 40, "seniority": 20},
          "recency_window_months": 36, "seniority_level": null}'
        CHECK (jsonb_typeof(match_settings) = 'object'),
    ADD COLUMN match_settings_version integer NOT NULL DEFAULT 1
        CHECK (match_settings_version >= 1);

CREATE TABLE resume_parses (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    document_id uuid NOT NULL,
    status text NOT NULL
        CHECK (status IN ('pending', 'awaiting_consent', 'succeeded', 'failed')),
    extractor text NOT NULL CHECK (extractor IN ('pdf_text', 'docx_text', 'vision_ocr')),
    parser_version text NOT NULL CHECK (char_length(parser_version) BETWEEN 1 AND 32),
    -- Candidate PII, as are the warnings and the profile.
    source_text text,
    source_text_sha256 bytea,
    page_map jsonb NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(page_map) = 'array'),
    authenticity_warnings jsonb NOT NULL DEFAULT '[]'
        CHECK (jsonb_typeof(authenticity_warnings) = 'array'),
    hidden_text_removed integer NOT NULL DEFAULT 0 CHECK (hidden_text_removed >= 0),
    parsed_profile_json jsonb CHECK (jsonb_typeof(parsed_profile_json) = 'object'),
    consent_grant_id uuid,
    failure_code text CHECK (failure_code IN ('no_text_layer', 'unreadable', 'too_large',
        'no_text', 'invalid_profile', 'ai_not_configured', 'capability_unsupported',
        'provider_error')),
    attempt integer NOT NULL DEFAULT 0 CHECK (attempt >= 0),
    received_on date NOT NULL,
    created_at timestamptz NOT NULL,
    completed_at timestamptz,
    CHECK ((source_text IS NULL) = (source_text_sha256 IS NULL)),
    CHECK (source_text_sha256 = sha256(convert_to(source_text, 'UTF8'))),
    CHECK ((status = 'succeeded') = (parsed_profile_json IS NOT NULL)),
    CHECK (status <> 'succeeded' OR (source_text IS NOT NULL AND consent_grant_id IS NOT NULL)),
    CHECK ((status = 'failed') = (failure_code IS NOT NULL)),
    CHECK (extractor <> 'vision_ocr' OR source_text IS NULL OR consent_grant_id IS NOT NULL),
    UNIQUE (organization_id, business_unit_id, candidate_id, id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id, document_id)
        REFERENCES candidate_documents (organization_id, business_unit_id, candidate_id, id)
);

CREATE INDEX resume_parses_candidate_idx ON resume_parses
    (organization_id, business_unit_id, candidate_id, received_on DESC, created_at DESC);
CREATE INDEX resume_parses_document_idx
    ON resume_parses (organization_id, business_unit_id, document_id);
CREATE INDEX resume_parses_source_text_idx
    ON resume_parses (organization_id, source_text_sha256);

CREATE TABLE inbound_email_receipts (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    message_digest bytea NOT NULL CHECK (octet_length(message_digest) = 32),
    job_id uuid,
    sender_authentication jsonb CHECK (jsonb_typeof(sender_authentication) = 'object'),
    candidate_created boolean NOT NULL,
    candidate_id uuid NOT NULL,
    document_ids uuid[] NOT NULL,
    created_by jsonb NOT NULL CHECK ((
        jsonb_typeof(created_by) = 'object'
        AND created_by ->> 'kind' IN ('user', 'api_key')
        AND created_by ->> 'id' IS NOT NULL) IS TRUE),
    created_at timestamptz NOT NULL,
    -- The receipt key: no job is one destination, the unit.
    UNIQUE NULLS NOT DISTINCT (business_unit_id, message_digest, job_id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id)
        REFERENCES jobs (organization_id, business_unit_id, id)
);

CREATE INDEX inbound_email_receipts_candidate_idx
    ON inbound_email_receipts (organization_id, business_unit_id, candidate_id);

-- No dimension typmod and no vector index (ADR 0016 A4).
CREATE TABLE candidate_skill_embeddings (
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    resume_parse_id uuid NOT NULL,
    skill_index smallint NOT NULL CHECK (skill_index BETWEEN 0 AND 99),
    text_digest bytea NOT NULL CHECK (octet_length(text_digest) = 32),
    provider text NOT NULL CHECK (char_length(provider) BETWEEN 1 AND 64),
    model text NOT NULL CHECK (char_length(model) BETWEEN 1 AND 200),
    dimensions integer NOT NULL CHECK (dimensions BETWEEN 1 AND 16000),
    config_digest text NOT NULL CHECK (config_digest ~ '^[0-9a-f]{64}$'),
    embedding vector NOT NULL,
    consent_grant_id uuid NOT NULL,
    CHECK (vector_dims(embedding) = dimensions),
    PRIMARY KEY (resume_parse_id, skill_index, model),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id, resume_parse_id)
        REFERENCES resume_parses (organization_id, business_unit_id, candidate_id, id)
        ON DELETE CASCADE
);

CREATE INDEX candidate_skill_embeddings_candidate_idx
    ON candidate_skill_embeddings (organization_id, business_unit_id, candidate_id);

CREATE TABLE job_criterion_embeddings (
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    criterion_id uuid NOT NULL,
    text_digest bytea NOT NULL CHECK (octet_length(text_digest) = 32),
    provider text NOT NULL CHECK (char_length(provider) BETWEEN 1 AND 64),
    model text NOT NULL CHECK (char_length(model) BETWEEN 1 AND 200),
    dimensions integer NOT NULL CHECK (dimensions BETWEEN 1 AND 16000),
    config_digest text NOT NULL CHECK (config_digest ~ '^[0-9a-f]{64}$'),
    embedding vector NOT NULL,
    CHECK (vector_dims(embedding) = dimensions),
    PRIMARY KEY (job_id, criterion_id, model),
    FOREIGN KEY (organization_id, business_unit_id, job_id)
        REFERENCES jobs (organization_id, business_unit_id, id) ON DELETE CASCADE
);

CREATE TABLE application_fit_evaluations (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    application_id uuid NOT NULL,
    -- A copy of the application's, for the ranking order (§6.8).
    application_created_at timestamptz NOT NULL,
    candidate_id uuid NOT NULL,
    job_id uuid NOT NULL,
    resume_parse_id uuid NOT NULL,
    settings jsonb NOT NULL CHECK (jsonb_typeof(settings) = 'object'),
    settings_version integer NOT NULL CHECK (settings_version >= 1),
    criteria_digest bytea NOT NULL CHECK (octet_length(criteria_digest) = 32),
    consent_grant_id uuid NOT NULL,
    config_digest text NOT NULL CHECK (config_digest ~ '^[0-9a-f]{64}$'),
    overall_skill_sim integer NOT NULL CHECK (overall_skill_sim BETWEEN 0 AND 1000),
    recent_skill_sim integer NOT NULL CHECK (recent_skill_sim BETWEEN 0 AND 1000),
    seniority_fit integer CHECK (seniority_fit BETWEEN 0 AND 1000),
    fit_raw integer NOT NULL CHECK (fit_raw BETWEEN 0 AND 1000),
    score_halves integer NOT NULL CHECK (score_halves BETWEEN 0 AND 10),
    score_100 integer NOT NULL,
    tier text NOT NULL,
    criteria_details jsonb NOT NULL CHECK (jsonb_typeof(criteria_details) = 'array'),
    ai_audit_entry_id uuid NOT NULL,
    revision bigint NOT NULL CHECK (revision >= 1),
    evaluated_at timestamptz NOT NULL,
    CHECK (score_100 = score_halves * 10),
    CHECK (tier = CASE WHEN score_100 >= 80 THEN 'high'
                       WHEN score_100 >= 50 THEN 'medium'
                       ELSE 'low' END),
    UNIQUE (organization_id, application_id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id, application_id)
        REFERENCES applications (organization_id, business_unit_id, candidate_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id, application_id)
        REFERENCES applications (organization_id, business_unit_id, job_id, id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id, resume_parse_id)
        REFERENCES resume_parses (organization_id, business_unit_id, candidate_id, id)
);

CREATE INDEX application_fit_evaluations_ranking_idx ON application_fit_evaluations
    (organization_id, job_id, fit_raw DESC, application_created_at, application_id);
CREATE INDEX application_fit_evaluations_candidate_idx
    ON application_fit_evaluations (organization_id, business_unit_id, candidate_id);

CREATE TABLE job_rescore_runs (
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    calibration_version integer NOT NULL CHECK (calibration_version >= 0),
    match_settings_version integer NOT NULL DEFAULT 0 CHECK (match_settings_version >= 0),
    reason text NOT NULL CHECK (reason IN ('match_settings', 'calibration')),
    -- The last application ID a committed batch enqueued.
    cursor uuid,
    completed_at timestamptz,
    -- Advanced when evidence or scoring availability invalidates settlement.
    evidence_revision integer NOT NULL DEFAULT 0 CHECK (evidence_revision >= 0),
    -- The revision pinned by the started pass whose outcome is not recorded yet.
    pending_recovery_revision integer,
    last_recovery_at timestamptz,
    last_recovery_started_at timestamptz,
    outstanding_count bigint CHECK (outstanding_count >= 0),
    unsettled_recovery_passes integer NOT NULL DEFAULT 0 CHECK (unsettled_recovery_passes >= 0),
    incomplete_at timestamptz,
    incomplete_reason text
        CHECK (incomplete_reason IN ('attempts_exhausted', 'settlement_failed')),
    created_at timestamptz NOT NULL,
    CHECK (incomplete_reason IS NULL OR incomplete_at IS NOT NULL),
    PRIMARY KEY (job_id, calibration_version, match_settings_version),
    UNIQUE (organization_id, business_unit_id, job_id, calibration_version,
            match_settings_version),
    FOREIGN KEY (organization_id, business_unit_id, job_id)
        REFERENCES jobs (organization_id, business_unit_id, id) ON DELETE CASCADE
);

CREATE INDEX job_rescore_runs_unfinished_idx
    ON job_rescore_runs (created_at) WHERE completed_at IS NULL;

-- No foreign key to applications: each insert would lock the application row while the job row is
-- held. The erasure hook of the scoring change removes a candidate's rows.
CREATE TABLE job_rescore_recovery_attempts (
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    calibration_version integer NOT NULL,
    match_settings_version integer NOT NULL,
    application_id uuid NOT NULL,
    -- Identifies the scoring parse, consent grant and criteria digest; holds no source text.
    evidence_key bytea NOT NULL CHECK (octet_length(evidence_key) = 32),
    attempts smallint NOT NULL DEFAULT 0 CHECK (attempts BETWEEN 0 AND 3),
    PRIMARY KEY (job_id, calibration_version, match_settings_version, application_id,
                 evidence_key),
    FOREIGN KEY (organization_id, business_unit_id, job_id, calibration_version,
                 match_settings_version)
        REFERENCES job_rescore_runs (organization_id, business_unit_id, job_id,
                                     calibration_version, match_settings_version)
        ON DELETE CASCADE
);

DO $$
DECLARE
    table_name text;
BEGIN
    FOREACH table_name IN ARRAY ARRAY['resume_parses', 'inbound_email_receipts',
        'candidate_skill_embeddings', 'job_criterion_embeddings', 'application_fit_evaluations',
        'job_rescore_runs', 'job_rescore_recovery_attempts']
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
