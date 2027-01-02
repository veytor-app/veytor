-- Assessment provenance belongs to the transition. The audit actor remains the system.
ALTER TABLE stage_transitions
    DROP CONSTRAINT stage_transitions_moved_by_check,
    ADD CONSTRAINT stage_transitions_moved_by_check CHECK (
        jsonb_typeof(moved_by) = 'object'
        AND moved_by = jsonb_build_object('kind', moved_by -> 'kind', 'id', moved_by -> 'id')
        AND (moved_by ->> 'kind' IN ('user', 'api_key', 'candidate', 'assessment')) IS TRUE
        AND (moved_by ->> 'id' ~*
             '^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$') IS TRUE);

-- Each assessment invitation has one run, without a notification recipient.
ALTER TABLE stage_automation_runs
    DROP CONSTRAINT stage_automation_runs_check,
    DROP CONSTRAINT stage_automation_runs_outcome,
    ADD CONSTRAINT stage_automation_runs_check CHECK ((
        (automation_json ->> 'type' IN ('send_candidate_email', 'send_assessment') AND recipient_user_id IS NULL)
        OR (automation_json ->> 'type' = 'notify_users' AND recipient_user_id IS NOT NULL)) IS TRUE),
    ADD CONSTRAINT stage_automation_runs_outcome CHECK (CASE status
        WHEN 'skipped' THEN (outcome_code IN (
            'stage_left', 'candidate_erased', 'no_email', 'no_recipient', 'shared_record',
            'already_sent', 'template_archived', 'compliance_blocked', 'result_voided')) IS TRUE
        WHEN 'failed' THEN (outcome_code = 'send_failed') IS TRUE
        ELSE outcome_code IS NULL END);
