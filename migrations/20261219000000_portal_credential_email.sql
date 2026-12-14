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

-- A portal privacy request is stored once per client-generated key, within one candidate.
-- The client ID is the Idempotency-Key header; it is not the request's ID: the ID stays server-generated and organization-wide unique.
ALTER TABLE privacy_requests ADD COLUMN client_request_id uuid;
CREATE UNIQUE INDEX privacy_requests_client_request_id
    ON privacy_requests (organization_id, candidate_id, client_request_id)
    WHERE client_request_id IS NOT NULL;
