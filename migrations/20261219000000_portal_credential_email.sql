-- Existing credentials may have been delivered before an earlier email correction.
-- Revoke them before requiring an email digest on every newly issued credential.
SET LOCAL talvoro.system_access = 'on';

-- Wait for in-flight issuers before deleting. Redemption also takes links before sessions.
LOCK TABLE portal_links, portal_sessions IN ACCESS EXCLUSIVE MODE;

DELETE FROM portal_links;
DELETE FROM portal_sessions;

ALTER TABLE portal_links ADD COLUMN email_sha256 bytea NOT NULL
    CHECK (octet_length(email_sha256) = 32);
ALTER TABLE portal_sessions ADD COLUMN email_sha256 bytea NOT NULL
    CHECK (octet_length(email_sha256) = 32);
