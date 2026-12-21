ALTER TABLE llm_usage_records
    ADD COLUMN pending_job_id uuid,
    ADD COLUMN pending_unit_id uuid,
    ADD COLUMN pending_actor_kind text,
    ADD COLUMN pending_actor_id uuid,
    ADD COLUMN pending_until timestamptz,
    ADD COLUMN pending_prompt_version text,
    ADD CONSTRAINT architect_pending_context CHECK (
        CASE WHEN outcome = 'pending' THEN
            purpose = 'job.architect' AND operation = 'structured'
            AND pending_job_id IS NOT NULL AND pending_unit_id IS NOT NULL
            AND pending_actor_kind IS NOT NULL AND pending_actor_kind IN ('user', 'api_key')
            AND pending_actor_id IS NOT NULL
            AND pending_until IS NOT NULL AND pending_prompt_version IS NOT NULL
            AND provider IS NULL AND model IS NULL
            AND input_tokens = 0 AND output_tokens = 0 AND attempts = 0
            AND truncated_inputs = 0 AND duration_ms = 0
        ELSE
            pending_until IS NULL AND pending_prompt_version IS NULL
            AND pending_job_id IS NULL AND pending_unit_id IS NULL
            AND pending_actor_kind IS NULL AND pending_actor_id IS NULL
        END
    );

CREATE INDEX architect_pending_by_age ON llm_usage_records (organization_id, pending_until)
    WHERE outcome = 'pending';
