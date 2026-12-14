-- Session revocation flag (ADR 0003 section 2 amendment, ADR 0014 A1).
-- Nullable and not part of any key: setting it is a non-key update, so it never
-- waits behind a row lock taken FOR KEY SHARE. Readers treat a set flag as an
-- absent session whatever their clock says; the purge deletes flagged rows.
ALTER TABLE sessions ADD COLUMN revoked_at timestamptz;

CREATE INDEX sessions_revoked_at_idx ON sessions (revoked_at) WHERE revoked_at IS NOT NULL;
