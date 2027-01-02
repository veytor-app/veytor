-- The relay resolves only the organization of a verified send ID.
CREATE UNIQUE INDEX sourcing_profiles_notice_send
    ON candidate_sourcing_profiles ((privacy_notice_backstop->>'send_id'))
    WHERE privacy_notice_backstop->>'send_id' IS NOT NULL;

CREATE INDEX sourcing_profiles_notice_key
    ON candidate_sourcing_profiles (organization_id, (privacy_notice_backstop->>'link_key_id'), candidate_id)
    WHERE privacy_notice_backstop IS NOT NULL;

ALTER TABLE stage_automation_runs
    DROP CONSTRAINT stage_automation_runs_outcome,
    ADD CONSTRAINT stage_automation_runs_outcome CHECK (CASE status
        WHEN 'skipped' THEN (outcome_code IN
            (
            'stage_left', 'candidate_erased', 'no_email', 'no_recipient', 'shared_record', 'notice_not_given',
            'already_sent', 'template_archived', 'compliance_blocked', 'result_voided')) IS TRUE
        WHEN 'failed' THEN (outcome_code = 'send_failed') IS TRUE
        ELSE outcome_code IS NULL END);

ALTER TABLE candidate_sourcing_profiles
    ADD COLUMN privacy_notice_claimed_at timestamptz,
    ADD COLUMN privacy_notice_scheduled_at timestamptz,
    ADD COLUMN privacy_notice_redelivery boolean NOT NULL DEFAULT false,
    ADD COLUMN privacy_notice_failures integer NOT NULL DEFAULT 0 CHECK (privacy_notice_failures BETWEEN 0 AND 6);
