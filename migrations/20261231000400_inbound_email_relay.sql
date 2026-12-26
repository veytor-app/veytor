-- Inbound email (resume-parsing-matching-and-explainability §§7.1, 7.4; ADR 0016 A7). The
-- receipts table is already here.

-- The relay key: a key of one business unit that posts mailed-in messages and does nothing else.
-- At most one that is not revoked in each unit.
ALTER TABLE api_keys
    ADD COLUMN inbound_email_relay boolean NOT NULL DEFAULT false,
    ADD CONSTRAINT api_keys_relay_of_a_unit
        CHECK (NOT inbound_email_relay
               OR (kind = 'organization' AND business_unit_id IS NOT NULL));

CREATE UNIQUE INDEX api_keys_active_relay_idx
    ON api_keys (organization_id, business_unit_id)
    WHERE inbound_email_relay AND revoked_at IS NULL;

-- An application a staff member's accept of a mailed-in resume creates.
ALTER TABLE applications DROP CONSTRAINT applications_source_check;
ALTER TABLE applications
    ADD CONSTRAINT applications_source_check
        CHECK (source IN ('staff', 'talent_rediscovery', 'career_site', 'job_board', 'referral',
                          'email'));
