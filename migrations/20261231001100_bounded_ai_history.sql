-- Bounded reads of the AI audit chain (ADR 0012 section 6): each read of one candidate's history
-- starts at its own key, so a long history never makes it scan more rows than it returns.

-- The portal's list, newest first.
CREATE INDEX ai_scoring_audit_logs_candidate_recent_idx
    ON ai_scoring_audit_logs (organization_id, business_unit_id, candidate_id, occurred_at DESC, id);

-- The export's ascending pages and their high-water mark.
CREATE INDEX ai_scoring_audit_logs_candidate_seq_idx
    ON ai_scoring_audit_logs (organization_id, business_unit_id, candidate_id, chain_seq);

-- An export request is reached only by the route and the origin that created it, and a
-- self-service download only by the session that made it.
ALTER TABLE privacy_requests ADD COLUMN origin text
    CHECK (origin IN ('portal_export', 'staff', 'identity_confirmation'));
ALTER TABLE privacy_requests ADD COLUMN export_session_id uuid;
