-- Keep the prospect, sequence, candidate and job in the same unit.
ALTER TABLE job_prospects ADD UNIQUE (organization_id, business_unit_id, job_id, candidate_id, id);

CREATE TABLE outreach_enrollments (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    sequence_id uuid NOT NULL,
    prospect_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    status text NOT NULL CHECK (status IN ('active', 'replied', 'bounced', 'unsubscribed', 'completed')),
    end_reason text CHECK (end_reason IN ('all_steps_sent', 'cancelled', 'added_to_pipeline',
        'job_not_open', 'recipient_changed', 'sender_revoked', 'opted_out_elsewhere',
        'link_key_revoked', 'candidate_erased')),
    reply_channel text CHECK (reply_channel IN ('email', 'whatsapp', 'sms', 'application')),
    steps_snapshot jsonb NOT NULL CHECK (jsonb_typeof(steps_snapshot) = 'array'),
    locale text NOT NULL CHECK (locale IN ('en-US', 'pt-BR')),
    lawful_basis jsonb CHECK (jsonb_typeof(lawful_basis) = 'object'),
    email_address text,
    phone_address text,
    email_hash bytea CHECK (octet_length(email_hash) = 32),
    phone_hash bytea CHECK (octet_length(phone_hash) = 32),
    stop_email_hash bytea CHECK (octet_length(stop_email_hash) = 32),
    stop_phone_hash bytea CHECK (octet_length(stop_phone_hash) = 32),
    stop_hashes_expire_at timestamptz,
    recipient_country text NOT NULL CHECK (recipient_country ~ '^[A-Z]{2}$'),
    recipient_timezone text NOT NULL CHECK (recipient_timezone <> ''),
    sender_user_id uuid NOT NULL,
    contact_permission jsonb CHECK (jsonb_typeof(contact_permission) = 'object'),
    enrolled_at timestamptz NOT NULL,
    ended_at timestamptz,
    replied_at timestamptz,
    CHECK ((contact_permission IS NOT NULL) =
        jsonb_path_exists(steps_snapshot, '$[*] ? (@.channel == "sms" || @.channel == "whatsapp")')),
    CHECK ((lawful_basis IS NOT NULL) =
        jsonb_path_exists(steps_snapshot, '$[*] ? (@.channel == "email")')),
    CHECK ((status = 'completed') = (end_reason IS NOT NULL)),
    CHECK ((status = 'replied') = (reply_channel IS NOT NULL)),
    CHECK ((status = 'replied') = (replied_at IS NOT NULL)),
    CHECK ((status = 'active') = (ended_at IS NULL)),
    CHECK ((email_address IS NULL) = (email_hash IS NULL)),
    CHECK ((phone_address IS NULL) = (phone_hash IS NULL)),
    CHECK ((stop_hashes_expire_at IS NOT NULL) =
        (stop_email_hash IS NOT NULL OR stop_phone_hash IS NOT NULL)),
    CHECK (stop_hashes_expire_at IS NULL OR
        (status <> 'active' AND email_hash IS NULL AND phone_hash IS NULL)),
    UNIQUE (organization_id, business_unit_id, candidate_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id, candidate_id, prospect_id)
        REFERENCES job_prospects (organization_id, business_unit_id, job_id, candidate_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id, sequence_id)
        REFERENCES outreach_sequences (organization_id, business_unit_id, job_id, id),
    FOREIGN KEY (organization_id, sender_user_id) REFERENCES users (organization_id, id)
);

CREATE UNIQUE INDEX outreach_active_candidate
    ON outreach_enrollments (organization_id, business_unit_id, candidate_id)
    WHERE status = 'active';
CREATE UNIQUE INDEX outreach_active_email
    ON outreach_enrollments (organization_id, email_hash)
    WHERE status = 'active' AND email_hash IS NOT NULL;
CREATE UNIQUE INDEX outreach_active_phone
    ON outreach_enrollments (organization_id, phone_hash)
    WHERE status = 'active' AND phone_hash IS NOT NULL;
CREATE INDEX outreach_candidate_history
    ON outreach_enrollments (organization_id, business_unit_id, candidate_id, enrolled_at DESC, id DESC);
CREATE INDEX outreach_stop_expiry
    ON outreach_enrollments (organization_id, stop_hashes_expire_at)
    WHERE stop_hashes_expire_at IS NOT NULL;

CREATE TABLE outreach_messages (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    enrollment_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    direction text NOT NULL CHECK (direction IN ('outbound', 'inbound')),
    step_id uuid,
    step_index smallint CHECK (step_index >= 0),
    channel text NOT NULL CHECK (channel IN ('email', 'whatsapp', 'sms', 'application')),
    status text NOT NULL,
    earliest_at timestamptz,
    send_at timestamptz,
    subject text,
    body text,
    lawful_basis jsonb CHECK (jsonb_typeof(lawful_basis) = 'object'),
    facts_used jsonb CHECK (jsonb_typeof(facts_used) = 'array'),
    provider_message_hash bytea CHECK (octet_length(provider_message_hash) = 32),
    -- ADR 0017 B2: an alternate email sender must be checked separately at export.
    reply_sender_hash bytea CHECK (octet_length(reply_sender_hash) = 32),
    outcome_code text CHECK (outcome_code IN ('send_failed', 'hard_bounce', 'missing_fact',
        'no_channel_account', 'suppressed', 'opted_out', 'opted_out_elsewhere', 'address_busy',
        'replied', 'bounced', 'unsubscribed', 'cancelled_by_staff', 'added_to_pipeline',
        'job_not_open', 'recipient_changed', 'sender_revoked', 'guardrail_block',
        'notice_not_given', 'template_unchecked', 'link_key_revoked', 'candidate_erased')),
    undelivered_at timestamptz,
    link_key_id text CHECK (link_key_id <> ''),
    claimed_until timestamptz,
    claim_token uuid,
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    sent_at timestamptz,
    received_at timestamptz,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    CHECK (CASE direction WHEN 'outbound' THEN
        status IN ('scheduled', 'sending', 'sent', 'delivered', 'failed', 'skipped', 'cancelled')
        AND channel <> 'application' AND step_id IS NOT NULL AND step_index IS NOT NULL
        AND received_at IS NULL
    ELSE
        status = 'received' AND step_id IS NULL AND step_index IS NULL
        AND earliest_at IS NULL AND send_at IS NULL AND sent_at IS NULL
        AND received_at IS NOT NULL AND (body IS NULL OR char_length(body) <= 10000)
    END),
    CHECK (channel <> 'application' OR body IS NULL),
    CHECK ((status IN ('failed', 'skipped', 'cancelled')) = (outcome_code IS NOT NULL)),
    CHECK (lawful_basis IS NULL OR (direction = 'outbound' AND channel = 'email')),
    CHECK (facts_used IS NULL OR direction = 'outbound'),
    CHECK (reply_sender_hash IS NULL OR (direction = 'inbound' AND channel = 'email')),
    CHECK ((undelivered_at IS NULL AND link_key_id IS NULL)
        OR (direction = 'outbound' AND channel IN ('email', 'sms'))),
    CHECK ((claim_token IS NULL) = (claimed_until IS NULL)),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id, enrollment_id)
        REFERENCES outreach_enrollments (organization_id, business_unit_id, candidate_id, id)
);

CREATE UNIQUE INDEX outreach_message_dedup
    ON outreach_messages (organization_id, channel, direction, provider_message_hash)
    WHERE provider_message_hash IS NOT NULL;
CREATE INDEX outreach_message_timeline
    ON outreach_messages (organization_id, enrollment_id, created_at, id);

DO $$
DECLARE
    tenant_table text;
BEGIN
    FOREACH tenant_table IN ARRAY ARRAY[
        'outreach_enrollments', 'outreach_messages'
    ] LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', tenant_table);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', tenant_table);
        EXECUTE format(
            'CREATE POLICY tenant_isolation ON %I
                 USING (organization_id = (SELECT talvoro_current_organization())
                        OR (SELECT talvoro_system_access()))
                 WITH CHECK (organization_id = (SELECT talvoro_current_organization())
                             OR (SELECT talvoro_system_access()))',
            tenant_table);
    END LOOP;
END
$$;
