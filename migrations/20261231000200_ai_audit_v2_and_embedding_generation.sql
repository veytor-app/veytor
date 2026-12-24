-- AI audit encoding talvoro.ai-audit.v2 (ADR 0016 A6): the usage record becomes optional for a
-- score computed from stored embeddings, which made no candidate provider request. Historical
-- rows are not rewritten: their bytes and hashes stay as written under chain_version 1.
ALTER TABLE ai_scoring_audit_logs ALTER COLUMN usage_record_id DROP NOT NULL;
ALTER TABLE ai_scoring_audit_logs DROP CONSTRAINT ai_scoring_audit_logs_chain_version_check;
ALTER TABLE ai_scoring_audit_logs
    ADD CONSTRAINT ai_scoring_audit_logs_chain_version_check CHECK (chain_version IN (1, 2));
ALTER TABLE ai_scoring_audit_logs
    ADD CONSTRAINT ai_scoring_audit_logs_usage_record_check
    CHECK (usage_record_id IS NOT NULL OR (chain_version = 2 AND feature = 'fit.score'));

-- The account generation of an organization's LLM configuration, part of the embedding
-- configuration digest: a random value that changes with the key or the endpoint, so vectors of
-- one provider account are never compared with another's. It holds no secret and no account
-- identifier.
ALTER TABLE llm_credentials ADD COLUMN account_generation uuid NOT NULL DEFAULT gen_random_uuid();
