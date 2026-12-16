-- Scheduled object deletions (offers and onboarding spec §7.17, amending the consent and privacy
-- spec §5.7.1 and ADR 0004 §7). An `object_deletions` row becomes a deletion intent of its own:
-- it names the object, why it goes, and when it is due, and links an erasure request only when an
-- erasure wrote it. Two intents of one key with different due times coexist; a repeated insert of
-- the same intent is a no-op. A row whose object failed to delete records its failed attempts
-- and the time of its next one, so it never holds back the organization's later due rows.

-- The existing rows are an erasure's own: due when they were written. The table forces row-level
-- security, so the backfill reads every organization's rows under system access, for this
-- transaction only.
SELECT set_config('talvoro.system_access', 'on', true);

ALTER TABLE object_deletions
    ALTER COLUMN erasure_request_id DROP NOT NULL,
    ADD COLUMN due_at timestamptz,
    ADD COLUMN reason text,
    ADD COLUMN attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    ADD COLUMN next_attempt_at timestamptz;

UPDATE object_deletions SET due_at = created_at, reason = 'erasure';

ALTER TABLE object_deletions
    ALTER COLUMN due_at SET NOT NULL,
    ALTER COLUMN reason SET NOT NULL,
    ADD CONSTRAINT object_deletions_reason_check CHECK (
        reason IN ('erasure', 'superseded', 'disposed', 'upload_rejected', 'upload_reconcile')),
    DROP CONSTRAINT object_deletions_organization_id_erasure_request_id_object__key,
    ADD CONSTRAINT object_deletions_intent_key UNIQUE (organization_id, object_key, due_at);

SELECT set_config('talvoro.system_access', 'off', true);

-- The deletion worker reads an organization's due rows oldest first; an erasure's job reads its
-- request's rows.
DROP INDEX object_deletions_age_idx;
CREATE INDEX object_deletions_due_idx ON object_deletions (organization_id, due_at);
CREATE INDEX object_deletions_request_idx ON object_deletions (organization_id, erasure_request_id)
    WHERE erasure_request_id IS NOT NULL;
