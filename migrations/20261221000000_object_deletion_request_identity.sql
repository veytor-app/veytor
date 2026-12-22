-- Preserve each erasure request's association and every intent's due time. The prior
-- constraint already makes each (organization, key, due time) unique, so every existing row
-- satisfies the new constraint without a data rewrite. Equal standalone intents still deduplicate.
ALTER TABLE object_deletions
    DROP CONSTRAINT object_deletions_intent_key,
    ADD CONSTRAINT object_deletions_intent_key
        UNIQUE NULLS NOT DISTINCT (organization_id, erasure_request_id, object_key, due_at);

-- The worker reads oldest first and resumes from the last row it examined.
DROP INDEX object_deletions_due_idx;
CREATE INDEX object_deletions_due_idx ON object_deletions (organization_id, due_at, created_at, id);
