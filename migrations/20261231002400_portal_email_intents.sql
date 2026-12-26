-- Portal emails that are owed a send or a record (consent and privacy spec §7.3, §7.9).
--
-- A row is written in the transaction that creates the sign-in link or the request, and is deleted
-- when its email is recorded as sent or refused (`sign_in_link`) or claimed for its one send
-- (`request_confirmation`). It holds identifiers only: no token, no address, no message.

CREATE TABLE portal_email_intents (
    -- The portal link's ID or the privacy request's ID.
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('sign_in_link', 'request_confirmation')),
    created_at timestamptz NOT NULL,
    FOREIGN KEY (organization_id, business_unit_id)
        REFERENCES business_units (organization_id, id)
);

CREATE INDEX portal_email_intents_due_idx ON portal_email_intents (kind, created_at);
CREATE INDEX portal_email_intents_candidate_idx
    ON portal_email_intents (organization_id, business_unit_id, candidate_id);

ALTER TABLE portal_email_intents ENABLE ROW LEVEL SECURITY;
ALTER TABLE portal_email_intents FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON portal_email_intents
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));
