-- Keep the position of a rejected notice across an interrupted worker sweep. The sweep
-- still uses the original due date for priority among notices with the same retry position.
ALTER TABLE candidates ADD COLUMN privacy_notice_last_rejected_at_micros bigint;

CREATE INDEX candidates_privacy_notice_retry_idx ON candidates (
    organization_id,
    (COALESCE(privacy_notice_last_rejected_at_micros, 0)),
    (COALESCE(privacy_notice_due_at, 'infinity'::timestamptz)),
    id
) WHERE privacy_notice_status = 'pending' AND privacy_notice_claim_id IS NULL AND anonymized_at IS NULL;
