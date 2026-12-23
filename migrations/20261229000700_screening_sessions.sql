-- Screening sessions, their messages, and the opt-out list (docs/specs/async-messaging-screening.md
-- §5.3, §5.4, §5.6, §5.7; ADR 0018).
--
-- A session belongs to the application's business unit. `recipient_address` is the contact at the
-- start: candidate PII, as are the bodies of messages, and erasure nulls them with their hashes.
-- `messaging_suppressions` holds no candidate ID and no address, so erasure keeps it.
--
-- A provider's message ID is never stored, only its keyed hash (ADR 0018 A6).
--
-- The consent ledger gains the source `screening`, whose evidence is the ID of our own inbound
-- message row. The ledger stays append-only.

CREATE TABLE messaging_sessions (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    application_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    channel text NOT NULL CHECK (channel IN ('whatsapp', 'sms', 'email')),
    account_id uuid,
    recipient_address text CHECK (char_length(recipient_address) BETWEEN 1 AND 320),
    recipient_unverified_at timestamptz,
    recipient_confirmed jsonb CHECK (jsonb_typeof(recipient_confirmed) = 'object'),
    address_hash bytea CHECK (octet_length(address_hash) = 32),
    locale text NOT NULL CHECK (locale IN ('en-US', 'pt-BR')),
    status text NOT NULL CHECK (status IN ('initiated', 'awaiting_consent', 'in_question_loop',
                                           'completed', 'opted_out', 'expired')),
    end_reason text CHECK (end_reason IN ('no_reply', 'cancelled', 'recipient_changed',
                                          'delivery_failed', 'candidate_erased')),
    ai_review text NOT NULL CHECK (ai_review IN ('pending', 'granted', 'declined')),
    ai_review_refusal text CHECK (ai_review_refusal = 'number_unverified'),
    questions_snapshot jsonb NOT NULL CHECK (jsonb_typeof(questions_snapshot) = 'array'),
    notice_snapshot jsonb NOT NULL CHECK (jsonb_typeof(notice_snapshot) IN ('array', 'object')),
    turn integer NOT NULL DEFAULT 0 CHECK (turn >= 0),
    current_question_index smallint CHECK (current_question_index BETWEEN 0 AND 9),
    follow_up_pending boolean NOT NULL DEFAULT false,
    -- The execution claim of the turn job (ADR 0018 A3).
    turn_claim_token uuid,
    turn_claimed_until timestamptz,
    resume_pending boolean NOT NULL DEFAULT false,
    contact_permission jsonb CHECK (jsonb_typeof(contact_permission) = 'object'),
    last_inbound_at timestamptz,
    last_outbound_at timestamptz,
    opening_sent_at timestamptz,
    reply_due_at timestamptz,
    started_by jsonb NOT NULL CHECK (jsonb_typeof(started_by) = 'object'),
    started_at timestamptz NOT NULL,
    ended_at timestamptz,
    CHECK ((status = 'expired') = (end_reason IS NOT NULL)),
    CHECK ((status IN ('initiated', 'awaiting_consent', 'in_question_loop')) = (ended_at IS NULL)),
    CHECK ((channel = 'email') = (account_id IS NULL)),
    CHECK ((channel = 'email') = (contact_permission IS NULL)),
    CHECK (ai_review_refusal IS NULL OR ai_review = 'declined'),
    UNIQUE (organization_id, business_unit_id, id),
    UNIQUE (organization_id, id, candidate_id),
    FOREIGN KEY (organization_id, business_unit_id, job_id, application_id)
        REFERENCES applications (organization_id, business_unit_id, job_id, id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, account_id)
        REFERENCES messaging_channel_accounts (organization_id, id)
);

-- One open session per application, and one per number on an account, so an inbound message
-- reaches exactly one session.
CREATE UNIQUE INDEX messaging_sessions_open_application_idx
    ON messaging_sessions (application_id)
    WHERE status IN ('initiated', 'awaiting_consent', 'in_question_loop');
CREATE UNIQUE INDEX messaging_sessions_open_address_idx
    ON messaging_sessions (account_id, address_hash)
    WHERE status IN ('initiated', 'awaiting_consent', 'in_question_loop') AND account_id IS NOT NULL;
CREATE INDEX messaging_sessions_application_idx
    ON messaging_sessions (organization_id, application_id, started_at DESC);
CREATE INDEX messaging_sessions_candidate_idx
    ON messaging_sessions (organization_id, candidate_id);
CREATE INDEX messaging_sessions_reply_due_idx
    ON messaging_sessions (organization_id, reply_due_at)
    WHERE status IN ('initiated', 'awaiting_consent', 'in_question_loop');

CREATE FUNCTION talvoro_messaging_sessions_fixed_columns() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF NEW.organization_id <> OLD.organization_id
       OR NEW.business_unit_id <> OLD.business_unit_id
       OR NEW.job_id <> OLD.job_id
       OR NEW.application_id <> OLD.application_id
       OR NEW.candidate_id <> OLD.candidate_id
       OR NEW.channel <> OLD.channel
       OR NEW.account_id IS DISTINCT FROM OLD.account_id
       -- The contact and its hash are a snapshot: only erasure removes them.
       OR (NEW.recipient_address IS DISTINCT FROM OLD.recipient_address
           AND NEW.recipient_address IS NOT NULL)
       OR (NEW.address_hash IS DISTINCT FROM OLD.address_hash AND NEW.address_hash IS NOT NULL) THEN
        RAISE EXCEPTION 'a screening session''s application and recipient are fixed'
            USING ERRCODE = 'integrity_constraint_violation';
    END IF;
    IF OLD.status IN ('completed', 'opted_out', 'expired') AND NEW.status <> OLD.status THEN
        RAISE EXCEPTION 'a terminal screening status never changes'
            USING ERRCODE = 'integrity_constraint_violation';
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER messaging_sessions_fixed_columns
    BEFORE UPDATE ON messaging_sessions
    FOR EACH ROW EXECUTE FUNCTION talvoro_messaging_sessions_fixed_columns();

CREATE TABLE messaging_messages (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid NOT NULL,
    session_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    channel text NOT NULL CHECK (channel IN ('whatsapp', 'sms', 'email')),
    direction text NOT NULL CHECK (direction IN ('inbound', 'outbound')),
    role text NOT NULL,
    turn integer NOT NULL CHECK (turn >= 0),
    question_id uuid,
    content_kind text NOT NULL CHECK (content_kind IN ('text', 'audio', 'template')),
    body text,
    template jsonb CHECK (jsonb_typeof(template) = 'object'),
    provider_message_hash bytea CHECK (octet_length(provider_message_hash) = 32),
    proof_issue_seq bigint,
    delivery_status text CHECK (delivery_status IN ('pending', 'sending', 'sent', 'delivered',
                                                    'read', 'failed', 'skipped')),
    -- The first claim of an outbound message: a retry never moves it. It decides which inbound
    -- messages can answer a prompt.
    first_claimed_at timestamptz,
    claimed_until timestamptz,
    claim_token uuid,
    attempts smallint NOT NULL DEFAULT 0 CHECK (attempts BETWEEN 0 AND 5),
    outcome_code text CHECK (outcome_code IN ('send_failed', 'window_closed', 'session_ended',
                                              'candidate_erased', 'suppressed')),
    received_at timestamptz,
    -- An inbound message that counts toward its turn, and one that waits for its prompt's send
    -- result to be written.
    counted boolean NOT NULL DEFAULT false,
    held boolean NOT NULL DEFAULT false,
    -- What binds a held message to a prompt, read again once the prompt's result is written: it
    -- pressed a choice button of the session, or replies to the message with this keyed hash.
    held_button boolean NOT NULL DEFAULT false,
    reply_context_hash bytea CHECK (octet_length(reply_context_hash) = 32),
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    CHECK (CASE direction
        WHEN 'outbound' THEN role IN ('opening', 'question', 'follow_up', 'resume', 'closing',
                                      'opt_out_ack', 'consent_ack')
                             AND delivery_status IS NOT NULL AND received_at IS NULL
                             AND NOT counted AND NOT held
        ELSE role IN ('choice', 'answer', 'follow_up_answer', 'resume_reply', 'opt_out', 'ignored')
             AND delivery_status IS NULL AND received_at IS NOT NULL
             AND first_claimed_at IS NULL AND NOT (counted AND held)
    END),
    FOREIGN KEY (organization_id, business_unit_id, session_id)
        REFERENCES messaging_sessions (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, session_id, candidate_id)
        REFERENCES messaging_sessions (organization_id, id, candidate_id)
);

-- The deduplication key of inbound messages, also used to match delivery receipts (spec §7.6).
CREATE UNIQUE INDEX messaging_messages_provider_hash_idx
    ON messaging_messages (organization_id, channel, direction, provider_message_hash)
    WHERE provider_message_hash IS NOT NULL;
CREATE INDEX messaging_messages_session_idx
    ON messaging_messages (organization_id, session_id, turn, created_at);
CREATE INDEX messaging_messages_candidate_idx
    ON messaging_messages (organization_id, candidate_id);
CREATE INDEX messaging_messages_deliverable_idx
    ON messaging_messages (organization_id, updated_at)
    WHERE delivery_status IN ('pending', 'sending');

CREATE FUNCTION talvoro_messaging_messages_fixed_columns() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF NEW.organization_id <> OLD.organization_id
       OR NEW.business_unit_id <> OLD.business_unit_id
       OR NEW.session_id <> OLD.session_id
       OR NEW.candidate_id <> OLD.candidate_id
       OR NEW.channel <> OLD.channel
       OR NEW.direction <> OLD.direction THEN
        RAISE EXCEPTION 'a screening message''s session is fixed after creation'
            USING ERRCODE = 'integrity_constraint_violation';
    END IF;
    IF OLD.first_claimed_at IS NOT NULL
       AND NEW.first_claimed_at IS DISTINCT FROM OLD.first_claimed_at THEN
        RAISE EXCEPTION 'the first claim of a message never changes'
            USING ERRCODE = 'integrity_constraint_violation';
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER messaging_messages_fixed_columns
    BEFORE UPDATE ON messaging_messages
    FOR EACH ROW EXECUTE FUNCTION talvoro_messaging_messages_fixed_columns();

CREATE TABLE messaging_suppressions (
    organization_id uuid NOT NULL REFERENCES organizations (id),
    channel text NOT NULL CHECK (channel IN ('whatsapp', 'sms', 'email')),
    address_hash bytea NOT NULL CHECK (octet_length(address_hash) = 32),
    business_unit_id uuid,
    source text NOT NULL CHECK (source IN ('keyword', 'page', 'provider')),
    created_at timestamptz NOT NULL,
    PRIMARY KEY (organization_id, channel, address_hash),
    FOREIGN KEY (organization_id, business_unit_id)
        REFERENCES business_units (organization_id, id)
);

ALTER TABLE messaging_sessions ENABLE ROW LEVEL SECURITY;
ALTER TABLE messaging_sessions FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON messaging_sessions
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));

ALTER TABLE messaging_messages ENABLE ROW LEVEL SECURITY;
ALTER TABLE messaging_messages FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON messaging_messages
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));

ALTER TABLE messaging_suppressions ENABLE ROW LEVEL SECURITY;
ALTER TABLE messaging_suppressions FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON messaging_suppressions
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));

ALTER TABLE privacy_consents DROP CONSTRAINT privacy_consents_source_check;
ALTER TABLE privacy_consents ADD CONSTRAINT privacy_consents_source_check
    CHECK (source IN ('portal', 'staff_recorded', 'application_form', 'screening'));

-- A screening row's evidence is the ID of our own message row: a provider's message ID encodes
-- the phone number, and the ledger keeps its rows after erasure. Every other source keeps the
-- Message-ID shape.
ALTER TABLE privacy_consents DROP CONSTRAINT privacy_consents_evidence_message_id_check;
ALTER TABLE privacy_consents ADD CONSTRAINT privacy_consents_evidence_message_id_check
    CHECK (CASE
        WHEN source = 'screening' THEN
            (action = 'expired' AND evidence_message_id IS NULL)
            OR (evidence_message_id IS NOT NULL AND evidence_message_id
                ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$')
        ELSE evidence_message_id IS NULL
             OR evidence_message_id ~ '^[A-Za-z0-9._-]{1,128}@[A-Za-z0-9.-]{1,253}$'
    END);
