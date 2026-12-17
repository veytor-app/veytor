-- The newest invitation row of an address, in any status (spec §5.6, §7.5; ADR 0007 §2). The
-- guarded invitation writes read it with a limit of one row while they hold the organization
-- lock, so an address with many revoked invitations does not lengthen the lock.
--
-- A plain index (no `CONCURRENTLY`, so the migration runs in its transaction), and idempotent:
-- running the statement twice changes nothing.
CREATE INDEX IF NOT EXISTS invitations_address_history_idx
    ON invitations (organization_id, email, created_at DESC);
