-- Fast Apply intake (career-site-and-fast-apply §§5.11, 7.6; ADR 0014 A1 and A5): what the code
-- that writes submissions needs beyond their storage.

SET LOCAL talvoro.system_access = 'on';

ALTER TABLE application_submissions
    ADD CONSTRAINT application_submissions_organization_key UNIQUE (organization_id, id);

-- A code challenge names a submission that exists, in its own organization. No cascade: whatever
-- removes a submission retires its challenges first.
ALTER TABLE identity_challenges
    ADD CONSTRAINT identity_challenges_submission_fkey
        FOREIGN KEY (organization_id, submission_id)
        REFERENCES application_submissions (organization_id, id);

ALTER TABLE portal_links
    ADD CONSTRAINT portal_links_submission_link_key
        UNIQUE (organization_id, business_unit_id, application_submission_id, id);

-- The confirmation emails still to be sent (ADR 0014 A1). A row is the sendable payload: deleting
-- it retires the email. It holds no token. The link's token is derived from the link and
-- `token_nonce` under the identity digest key.
CREATE TABLE confirmation_email_outbox (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    application_submission_id uuid NOT NULL,
    portal_link_id uuid NOT NULL UNIQUE,
    recipient text NOT NULL CHECK (char_length(recipient) BETWEEN 3 AND 320),
    locale text NOT NULL CHECK (locale IN ('en-US', 'pt-BR')),
    token_nonce bytea NOT NULL CHECK (octet_length(token_nonce) = 16),
    created_at timestamptz NOT NULL,
    -- Set once, by the durable claim of the one send attempt.
    claimed_at timestamptz,
    FOREIGN KEY (organization_id, business_unit_id, application_submission_id)
        REFERENCES application_submissions (organization_id, business_unit_id, id),
    -- The exact queued link, of that submission.
    FOREIGN KEY (organization_id, business_unit_id, application_submission_id, portal_link_id)
        REFERENCES portal_links
            (organization_id, business_unit_id, application_submission_id, id)
);

CREATE INDEX confirmation_email_outbox_submission_idx
    ON confirmation_email_outbox (organization_id, application_submission_id);
CREATE INDEX confirmation_email_outbox_unclaimed_idx
    ON confirmation_email_outbox (created_at) WHERE claimed_at IS NULL;

ALTER TABLE confirmation_email_outbox ENABLE ROW LEVEL SECURITY;
ALTER TABLE confirmation_email_outbox FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON confirmation_email_outbox
    USING (organization_id = (SELECT talvoro_current_organization())
        OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization())
        OR (SELECT talvoro_system_access()));

-- The latest time the storage backend can still apply the write of an orphan's object, when the
-- adapter gives such a bound. Recorded before the PUT.
ALTER TABLE upload_orphans
    ADD COLUMN writes_end_by timestamptz,
    ADD CONSTRAINT upload_orphans_writes_end_after_creation CHECK (writes_end_by >= created_at);

-- The confirmation email allowances (§§5.12, 7.6). Both count per UTC day, so they cannot use
-- the hourly counter table, whose rows are purged as soon as their hour ends.
CREATE TABLE confirmation_email_windows (
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    contact_key_digest bytea NOT NULL CHECK (octet_length(contact_key_digest) = 32),
    day date NOT NULL,
    sent integer NOT NULL CHECK (sent > 0),
    PRIMARY KEY (organization_id, business_unit_id, contact_key_digest, day),
    FOREIGN KEY (organization_id, business_unit_id)
        REFERENCES business_units (organization_id, id)
);

CREATE TABLE confirmation_email_days (
    organization_id uuid NOT NULL REFERENCES organizations (id),
    day date NOT NULL,
    sent integer NOT NULL CHECK (sent > 0),
    -- When the day's first email was refused at the organization's ceiling.
    reached_at timestamptz,
    PRIMARY KEY (organization_id, day)
);

DO $$
DECLARE
    counter text;
BEGIN
    FOREACH counter IN ARRAY ARRAY['confirmation_email_windows', 'confirmation_email_days']
    LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', counter);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', counter);
        EXECUTE format(
            'CREATE POLICY tenant_isolation ON %I
                 USING (organization_id = (SELECT talvoro_current_organization())
                     OR (SELECT talvoro_system_access()))
                 WITH CHECK (organization_id = (SELECT talvoro_current_organization())
                     OR (SELECT talvoro_system_access()))', counter);
    END LOOP;
END $$;
