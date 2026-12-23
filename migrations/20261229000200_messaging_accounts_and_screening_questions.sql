-- Messaging channel accounts and screening question sets (docs/specs/async-messaging-screening.md
-- §5.1, §5.2, §7.3, §7.4; ADR 0018 A1).
--
-- `messaging_channel_accounts`: one row per provider account of an organization. Every secret is
-- stored only as ciphertext: AES-256-GCM output under `SECRETS_ENCRYPTION_KEYS` (a format byte,
-- the key version, the nonce, and the ciphertext with its tag), bound to the organization, this
-- table, and the column (ADR 0003 §6). `webhook_secret_digest` is a one-way digest of the webhook
-- secret that only enforces ADR 0018 A1's ownership rule (two organizations never share the app
-- secret that signs their webhooks); it cannot recover the secret.
--
-- `verification_revision` advances in the same statement as every change to the account's
-- verification material, routing identity, or status (ADR 0018 A1, A2), so a check that read an
-- older revision can never commit.
--
-- `screening_question_sets`: at most one per job. Both tables have row-level security enabled and
-- forced with the `tenant_isolation` policy.

CREATE TABLE messaging_channel_accounts (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    kind text NOT NULL CHECK (kind IN ('whatsapp', 'sms')),
    adapter text NOT NULL,
    display_name text NOT NULL
        CHECK (char_length(display_name) BETWEEN 1 AND 80 AND display_name = btrim(display_name)),
    sender_id text NOT NULL CHECK (char_length(sender_id) BETWEEN 1 AND 64),
    provider_account_id text NOT NULL CHECK (char_length(provider_account_id) BETWEEN 1 AND 64),
    access_secret bytea NOT NULL CHECK (octet_length(access_secret) >= 33),
    webhook_secret bytea CHECK (octet_length(webhook_secret) >= 33),
    webhook_secret_digest bytea CHECK (octet_length(webhook_secret_digest) = 32),
    verify_token bytea CHECK (octet_length(verify_token) >= 33),
    templates jsonb NOT NULL DEFAULT '{}'
        CHECK (jsonb_typeof(templates) = 'object'),
    status text NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'disabled')),
    verification_revision bigint NOT NULL DEFAULT 1 CHECK (verification_revision >= 1),
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    CHECK ((kind = 'whatsapp' AND adapter = 'whatsapp_cloud')
           OR (kind = 'sms' AND adapter = 'twilio')),
    -- The WhatsApp account has its app secret (with its digest) and its handshake token; the SMS
    -- account has neither, and no templates.
    CHECK (CASE kind
        WHEN 'whatsapp' THEN webhook_secret IS NOT NULL AND webhook_secret_digest IS NOT NULL
                             AND verify_token IS NOT NULL
        ELSE webhook_secret IS NULL AND webhook_secret_digest IS NULL AND verify_token IS NULL
             AND templates = '{}'::jsonb
    END),
    UNIQUE (organization_id, id)
);

-- At most one active account per organization and kind (spec §5.1).
CREATE UNIQUE INDEX messaging_channel_accounts_active_kind_idx
    ON messaging_channel_accounts (organization_id, kind) WHERE status = 'active';

-- A provider account belongs to one organization: the normalized provider account ID is unique
-- per kind across organizations, whatever the row's status (ADR 0018 A1).
CREATE UNIQUE INDEX messaging_channel_accounts_provider_owner_idx
    ON messaging_channel_accounts (kind, lower(provider_account_id));

-- Two organizations never share the app secret that signs their webhooks (ADR 0018 A1).
CREATE UNIQUE INDEX messaging_channel_accounts_webhook_secret_digest_idx
    ON messaging_channel_accounts (webhook_secret_digest) WHERE webhook_secret_digest IS NOT NULL;

CREATE FUNCTION talvoro_messaging_accounts_fixed_columns() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF NEW.organization_id <> OLD.organization_id
       OR NEW.kind <> OLD.kind
       OR NEW.adapter <> OLD.adapter THEN
        RAISE EXCEPTION 'a messaging account''s organization and kind are fixed after creation'
            USING ERRCODE = 'integrity_constraint_violation';
    END IF;
    IF NEW.verification_revision < OLD.verification_revision THEN
        RAISE EXCEPTION 'a messaging account''s verification revision never goes back'
            USING ERRCODE = 'integrity_constraint_violation';
    END IF;
    IF OLD.status = 'disabled' AND NEW.status <> 'disabled' THEN
        RAISE EXCEPTION 'a disabled messaging account stays disabled'
            USING ERRCODE = 'integrity_constraint_violation';
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER messaging_accounts_fixed_columns
    BEFORE UPDATE ON messaging_channel_accounts
    FOR EACH ROW EXECUTE FUNCTION talvoro_messaging_accounts_fixed_columns();

ALTER TABLE messaging_channel_accounts ENABLE ROW LEVEL SECURITY;
ALTER TABLE messaging_channel_accounts FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON messaging_channel_accounts
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));

CREATE TABLE screening_question_sets (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    -- [ { id, text, criteria: [ { id, text } ], follow_up } ], 1 to 10 questions; the shape is
    -- checked by the application, which knows the character limits.
    questions jsonb NOT NULL
        CHECK (jsonb_typeof(questions) = 'array'
               AND jsonb_array_length(questions) BETWEEN 1 AND 10),
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    UNIQUE (job_id),
    FOREIGN KEY (organization_id, business_unit_id, job_id)
        REFERENCES jobs (organization_id, business_unit_id, id)
);

CREATE FUNCTION talvoro_screening_question_sets_fixed_columns() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF NEW.organization_id <> OLD.organization_id
       OR NEW.business_unit_id <> OLD.business_unit_id
       OR NEW.job_id <> OLD.job_id THEN
        RAISE EXCEPTION 'a question set''s job is fixed after creation'
            USING ERRCODE = 'integrity_constraint_violation';
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER screening_question_sets_fixed_columns
    BEFORE UPDATE ON screening_question_sets
    FOR EACH ROW EXECUTE FUNCTION talvoro_screening_question_sets_fixed_columns();

ALTER TABLE screening_question_sets ENABLE ROW LEVEL SECURITY;
ALTER TABLE screening_question_sets FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON screening_question_sets
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));


-- Installation-wide check of the stable screening hash key (ADR 0018 A6).
-- The check is a keyed digest of a constant, never the key.
CREATE TABLE screening_key_check (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    check_value bytea NOT NULL CHECK (octet_length(check_value) = 32),
    created_at timestamptz NOT NULL DEFAULT now()
);
