-- The ranking and re-score triggers look up one candidate's applications, and the failed AI calls
-- of one application, for every application or candidate written. Neither lookup had an index, so
-- an import read every row of the organization for each row it wrote.
--
-- Under forced row-level security PostgreSQL uses an index for a condition only when its operator
-- is leakproof. `->>` is not, so the subject index cannot narrow the audit lookup.
CREATE INDEX IF NOT EXISTS applications_candidate_lookup_idx ON applications (organization_id, candidate_id);

CREATE INDEX IF NOT EXISTS audit_logs_failed_ai_call_idx ON audit_logs (organization_id, business_unit_id)
    WHERE action = 'ai.failed_after_call';
