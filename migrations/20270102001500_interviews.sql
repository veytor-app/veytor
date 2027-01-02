-- Interviews, their transcripts and the search index, and the attempts and turns of the AI
-- interview room (interviews spec §§5.1–5.4; ADR 0026). No foreign key cascades.
CREATE TABLE interviews (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    application_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    stage_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('ai_autonomous_voice', 'human_with_ai_copilot')),
    status text NOT NULL CHECK (status IN (
        'awaiting_speakers', 'ready', 'invited', 'in_progress', 'completed', 'incomplete',
        'opted_out', 'expired', 'cancelled', 'purged')),
    locale text NOT NULL CHECK (locale IN ('en-US', 'pt-BR')),
    interviewer_user_id uuid,
    created_by uuid NOT NULL,
    -- Human uploads are bound to their grant's ledger position, even on a held clock.
    creation_grant_at timestamptz,
    CHECK (kind <> 'human_with_ai_copilot' OR creation_grant_at IS NOT NULL),
    -- The cues as the uploaded file labelled them. A role change writes the transcript again
    -- from these.
    uploaded_cues_json jsonb
        CHECK (uploaded_cues_json IS NULL OR jsonb_typeof(uploaded_cues_json) = 'array'),
    speaker_roles jsonb
        CHECK (speaker_roles IS NULL OR jsonb_typeof(speaker_roles) = 'array'),
    transcript_segments_json jsonb
        CHECK (transcript_segments_json IS NULL
               OR jsonb_typeof(transcript_segments_json) = 'array'),
    transcript_source text CHECK (transcript_source IN ('webvtt', 'ai_room')),
    duration_ms integer CHECK (duration_ms >= 0),
    recording_object_key text CHECK (char_length(recording_object_key) BETWEEN 1 AND 512),
    recording_content_kind text
        CHECK (recording_content_kind IN ('video/mp4', 'video/webm', 'audio/webm')),
    recording_size_bytes bigint CHECK (recording_size_bytes > 0),
    recording_sha256 bytea CHECK (octet_length(recording_sha256) = 32),
    recording_uploaded_at timestamptz,
    question_count smallint CHECK (question_count BETWEEN 3 AND 8),
    practice_attempts_used smallint NOT NULL DEFAULT 0 CHECK (practice_attempts_used >= 0),
    official_attempts_used smallint NOT NULL DEFAULT 0 CHECK (official_attempts_used >= 0),
    max_practice_attempts smallint NOT NULL DEFAULT 3 CHECK (max_practice_attempts = 3),
    max_official_attempts smallint NOT NULL DEFAULT 2 CHECK (max_official_attempts = 2),
    link_version integer NOT NULL DEFAULT 1 CHECK (link_version >= 1),
    expires_at timestamptz,
    opted_out_at timestamptz,
    created_at timestamptz NOT NULL,
    completed_at timestamptz,
    purged_at timestamptz,
    CHECK (practice_attempts_used <= max_practice_attempts),
    CHECK (official_attempts_used <= max_official_attempts),
    -- The states of each kind (spec §6.1).
    CHECK (status = 'purged'
           OR (kind = 'human_with_ai_copilot' AND status IN ('awaiting_speakers', 'ready'))
           OR (kind = 'ai_autonomous_voice'
               AND status NOT IN ('awaiting_speakers', 'ready'))),
    CHECK (kind <> 'human_with_ai_copilot'
           OR (num_nonnulls(question_count, expires_at, opted_out_at) = 0
               AND practice_attempts_used = 0 AND official_attempts_used = 0
               AND interviewer_user_id IS NOT NULL)),
    CHECK (kind <> 'ai_autonomous_voice'
           OR num_nonnulls(interviewer_user_id, speaker_roles, uploaded_cues_json) = 0),
    CHECK (transcript_segments_json IS NULL OR transcript_source IS NOT NULL),
    CHECK (num_nulls(recording_object_key, recording_content_kind, recording_size_bytes,
                     recording_sha256, recording_uploaded_at) IN (0, 5)),
    CHECK (status <> 'awaiting_speakers'
           OR (uploaded_cues_json IS NOT NULL
               AND num_nonnulls(speaker_roles, transcript_segments_json) = 0)),
    CHECK (status <> 'ready'
           OR num_nulls(uploaded_cues_json, speaker_roles, transcript_segments_json) = 0),
    CHECK ((status = 'opted_out') = (opted_out_at IS NOT NULL) OR status = 'purged'),
    CHECK ((status = 'purged') = (purged_at IS NOT NULL)),
    CHECK (status <> 'purged'
           OR num_nonnulls(uploaded_cues_json, speaker_roles, transcript_segments_json,
                           recording_object_key) = 0),
    UNIQUE (organization_id, business_unit_id, id),
    UNIQUE (organization_id, business_unit_id, id, kind),
    FOREIGN KEY (organization_id, business_unit_id, job_id, application_id)
        REFERENCES applications (organization_id, business_unit_id, job_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id, candidate_id)
        REFERENCES applications (organization_id, business_unit_id, job_id, candidate_id),
    FOREIGN KEY (organization_id, business_unit_id, job_id, stage_id)
        REFERENCES pipeline_stages (organization_id, business_unit_id, job_id, id),
    FOREIGN KEY (organization_id, interviewer_user_id)
        REFERENCES users (organization_id, id),
    FOREIGN KEY (organization_id, created_by)
        REFERENCES users (organization_id, id)
);

CREATE INDEX interviews_application_idx
    ON interviews (organization_id, business_unit_id, application_id, created_at, id);
CREATE INDEX interviews_candidate_idx ON interviews (organization_id, candidate_id);

-- The search index of a transcript. `search_vector` is written by the application from its own
-- word split, and every search names one interview, so the primary key is the only index
-- (ADR 0026 A1).
CREATE TABLE interview_transcript_segments (
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    interview_id uuid NOT NULL,
    segment_id integer NOT NULL CHECK (segment_id >= 1),
    speaker text NOT NULL
        CHECK (speaker IN ('candidate', 'interviewer', 'interviewer_ai', 'other')),
    start_ms integer NOT NULL CHECK (start_ms >= 0),
    end_ms integer NOT NULL,
    text text NOT NULL,
    search_vector tsvector NOT NULL,
    CHECK (end_ms >= start_ms),
    PRIMARY KEY (interview_id, segment_id),
    FOREIGN KEY (organization_id, business_unit_id, interview_id)
        REFERENCES interviews (organization_id, business_unit_id, id)
);

CREATE TABLE interview_attempts (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    interview_id uuid NOT NULL,
    interview_kind text NOT NULL DEFAULT 'ai_autonomous_voice'
        CHECK (interview_kind = 'ai_autonomous_voice'),
    mode text NOT NULL CHECK (mode IN ('practice', 'official')),
    number smallint NOT NULL CHECK (number >= 1),
    status text NOT NULL
        CHECK (status IN ('in_progress', 'completed', 'ended_by_candidate', 'timed_out')),
    plan jsonb CHECK (plan IS NULL OR jsonb_typeof(plan) = 'array'),
    started_at timestamptz NOT NULL,
    deadline_at timestamptz NOT NULL,
    ended_at timestamptz,
    recording_object_key text CHECK (char_length(recording_object_key) BETWEEN 1 AND 512),
    recording_size_bytes bigint CHECK (recording_size_bytes > 0),
    CHECK ((status = 'in_progress') = (ended_at IS NULL)),
    CHECK (mode = 'official' OR num_nonnulls(plan, recording_object_key) = 0),
    CHECK (num_nulls(recording_object_key, recording_size_bytes) IN (0, 2)),
    UNIQUE (organization_id, business_unit_id, id),
    UNIQUE (interview_id, mode, number),
    FOREIGN KEY (organization_id, business_unit_id, interview_id, interview_kind)
        REFERENCES interviews (organization_id, business_unit_id, id, kind)
);

CREATE UNIQUE INDEX interview_attempts_one_in_progress_idx
    ON interview_attempts (interview_id) WHERE status = 'in_progress';

CREATE TABLE interview_turns (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    attempt_id uuid NOT NULL,
    seq smallint NOT NULL CHECK (seq >= 1),
    kind text NOT NULL CHECK (kind IN ('question', 'follow_up', 'answer')),
    question_id text NOT NULL,
    client_turn_id uuid,
    text text NOT NULL CHECK (char_length(text) <= 20000),
    start_ms integer NOT NULL CHECK (start_ms >= 0),
    end_ms integer NOT NULL,
    created_at timestamptz NOT NULL,
    CHECK (end_ms >= start_ms),
    CHECK (client_turn_id IS NULL OR kind = 'answer'),
    UNIQUE (attempt_id, seq),
    UNIQUE (attempt_id, client_turn_id),
    FOREIGN KEY (organization_id, business_unit_id, attempt_id)
        REFERENCES interview_attempts (organization_id, business_unit_id, id)
);

-- The key is the identity of an upload, even if its interview or attempt is
-- deleted during streaming. The cleanup outbox outlives the parent rows.
CREATE TABLE interview_pending_uploads (
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    object_key text NOT NULL CHECK (char_length(object_key) BETWEEN 1 AND 512),
    interview_id uuid NOT NULL,
    attempt_id uuid,
    created_at timestamptz NOT NULL,
    PRIMARY KEY (organization_id, object_key),
    FOREIGN KEY (organization_id, business_unit_id)
        REFERENCES business_units (organization_id, id)
);
ALTER TABLE interview_pending_uploads ENABLE ROW LEVEL SECURITY;
ALTER TABLE interview_pending_uploads FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON interview_pending_uploads
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));

ALTER TABLE interviews ENABLE ROW LEVEL SECURITY;
ALTER TABLE interviews FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON interviews
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));

ALTER TABLE interview_transcript_segments ENABLE ROW LEVEL SECURITY;
ALTER TABLE interview_transcript_segments FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON interview_transcript_segments
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));

ALTER TABLE interview_attempts ENABLE ROW LEVEL SECURITY;
ALTER TABLE interview_attempts FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON interview_attempts
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));

ALTER TABLE interview_turns ENABLE ROW LEVEL SECURITY;
ALTER TABLE interview_turns FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON interview_turns
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));
