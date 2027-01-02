-- Async screening §5.5. The two session keys together bind the unit and candidate
-- to the same session. An audit reference must belong to that same candidate.
CREATE TABLE screening_answer_scores (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    session_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    question_id uuid NOT NULL,
    status text NOT NULL CHECK (status IN ('scored', 'not_scored')),
    reason text CHECK (reason IN ('ai_declined', 'no_consent', 'ai_not_configured',
        'capability_unsupported', 'no_answer', 'evaluation_failed', 'transcript_withdrawn')),
    score smallint CHECK (score BETWEEN 0 AND 100),
    criteria_results jsonb CHECK (jsonb_typeof(criteria_results) = 'array'),
    vague boolean,
    ai_audit_log_id uuid,
    scored_at timestamptz NOT NULL,
    CHECK ((status = 'scored') = (score IS NOT NULL)),
    CHECK ((status = 'not_scored') = (reason IS NOT NULL)),
    CHECK (status = 'scored' OR criteria_results IS NULL),
    UNIQUE (organization_id, session_id, question_id),
    FOREIGN KEY (organization_id, business_unit_id, session_id)
        REFERENCES messaging_sessions (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, session_id, candidate_id)
        REFERENCES messaging_sessions (organization_id, id, candidate_id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id, ai_audit_log_id)
        REFERENCES ai_scoring_audit_logs (organization_id, business_unit_id, candidate_id, id)
);

CREATE INDEX screening_answer_scores_candidate_idx
    ON screening_answer_scores (organization_id, business_unit_id, candidate_id);
ALTER TABLE screening_answer_scores ENABLE ROW LEVEL SECURITY;
ALTER TABLE screening_answer_scores FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON screening_answer_scores
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));

-- Erasure retains a pending key and deadlines for reconciliation, without its fingerprint.
-- Replace the unnamed key/metadata check from 20270102001600.
ALTER TABLE messaging_messages
    DROP CONSTRAINT messaging_messages_check4,
    ADD CONSTRAINT messaging_messages_audio_metadata CHECK (
        media_object_key IS NULL
        OR (media_sha256 IS NOT NULL AND media_bytes IS NOT NULL AND media_seconds IS NOT NULL)
        OR (media_upload_state = 'pending' AND media_sha256 IS NULL
            AND media_bytes IS NULL AND media_seconds IS NULL)
    );
