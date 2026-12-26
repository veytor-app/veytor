-- A talent search ranks stored data and calls no provider for a candidate, so its AI audit rows
-- have no usage record (ADR 0012 section 6). Like a stored-embedding score, only in version 2.
ALTER TABLE ai_scoring_audit_logs DROP CONSTRAINT ai_scoring_audit_logs_usage_record_check;
ALTER TABLE ai_scoring_audit_logs
    ADD CONSTRAINT ai_scoring_audit_logs_usage_record_check
    CHECK (usage_record_id IS NOT NULL
           OR (chain_version = 2 AND feature IN ('fit.score', 'talent.search')));
