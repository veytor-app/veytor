-- ADR 0026 A6. Keep the existing evidence checks and append-only triggers.
ALTER TABLE privacy_consents DROP CONSTRAINT privacy_consents_source_check;
ALTER TABLE privacy_consents ADD CONSTRAINT privacy_consents_source_check
    CHECK (source IN ('portal', 'staff_recorded', 'application_form', 'screening', 'interview_room'));

-- The count includes the initial claim. Clearing the deadline on completion
-- preserves the count so that retries cannot reset the transcription budget.
ALTER TABLE interview_turns
    ADD COLUMN claim_expires_at timestamptz,
    ADD COLUMN claim_count smallint NOT NULL DEFAULT 0,
    ADD CONSTRAINT interview_turns_claim_check CHECK (
        claim_count BETWEEN 0 AND 3
        AND (claim_count > 0 OR claim_expires_at IS NULL)
        AND (claim_count = 0 OR (kind = 'answer' AND client_turn_id IS NOT NULL))
    );
