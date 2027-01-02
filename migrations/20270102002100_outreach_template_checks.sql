-- The last result of the WhatsApp template check per account and template (outreach spec §5.9).
CREATE TABLE outreach_template_checks (
    organization_id uuid NOT NULL REFERENCES organizations (id),
    account_id uuid NOT NULL,
    template_name text NOT NULL CHECK (template_name <> ''),
    language text NOT NULL CHECK (language <> ''),
    account_revision timestamptz NOT NULL,
    template_sha256 bytea NOT NULL CHECK (octet_length(template_sha256) = 32),
    passed boolean NOT NULL,
    -- The parameters of the template's body and its fixed text, as read (ADR 0017 B1). Null
    -- when the account has no such template.
    body_parameters smallint CHECK (body_parameters >= 0),
    fixed_text jsonb,
    checked_at timestamptz NOT NULL,
    PRIMARY KEY (organization_id, account_id, template_name, language),
    FOREIGN KEY (organization_id, account_id)
        REFERENCES messaging_channel_accounts (organization_id, id)
);

ALTER TABLE outreach_template_checks ENABLE ROW LEVEL SECURITY;
ALTER TABLE outreach_template_checks FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON outreach_template_checks
    USING (organization_id = (SELECT talvoro_current_organization())
           OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization())
                OR (SELECT talvoro_system_access()));
