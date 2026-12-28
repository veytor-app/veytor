-- Interview booking: scheduling links, scheduled events and their reminders
-- (docs/specs/interview-scheduling.md §5.5 to §5.7, ADR 0023 A4).

-- Equality on uuid and text inside a GiST exclusion constraint. A trusted extension.
CREATE EXTENSION IF NOT EXISTS btree_gist;

CREATE TABLE scheduling_links (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    application_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    -- The application's stage at creation. Informational.
    stage_id uuid NOT NULL,
    pool_id uuid,
    interviewer_user_id uuid,
    -- Staff free text: never logged. Only erasure writes null.
    title text CHECK (char_length(title) BETWEEN 1 AND 120 AND title = btrim(title)),
    duration_minutes smallint NOT NULL
        CHECK (duration_minutes BETWEEN 15 AND 240 AND duration_minutes % 15 = 0),
    min_notice_minutes integer NOT NULL DEFAULT 720
        CHECK (min_notice_minutes BETWEEN 0 AND 10080),
    horizon_days smallint NOT NULL DEFAULT 14 CHECK (horizon_days BETWEEN 1 AND 60),
    status text NOT NULL
        CHECK (status IN ('open', 'booked', 'cancelled', 'expired', 'completed')),
    cancel_reason text
        CHECK (cancel_reason IN ('staff', 'candidate', 'candidate_erased')),
    link_version integer NOT NULL DEFAULT 1 CHECK (link_version >= 1),
    expires_at timestamptz NOT NULL,
    reschedule_count smallint NOT NULL DEFAULT 0 CHECK (reschedule_count BETWEEN 0 AND 3),
    -- Keyed digest of the address or number the link was last sent to, never the key itself.
    sent_to_digest bytea CHECK (octet_length(sent_to_digest) = 32),
    invitation_channel text NOT NULL
        CHECK (invitation_channel IN ('email', 'whatsapp', 'sms', 'shared', 'none')),
    invitation_delivery text NOT NULL
        CHECK (invitation_delivery IN ('pending', 'sending', 'sent', 'failed',
                                       'recipient_changed', 'no_channel', 'shared')),
    claimed_until timestamptz,
    claim_token uuid,
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts BETWEEN 0 AND 5),
    shared_at timestamptz,
    created_by jsonb NOT NULL CHECK (jsonb_typeof(created_by) = 'object'),
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    CHECK (num_nonnulls(pool_id, interviewer_user_id) = 1),
    CHECK ((status = 'cancelled') = (cancel_reason IS NOT NULL)),
    CHECK ((invitation_channel = 'none') = (invitation_delivery = 'no_channel')),
    CHECK ((invitation_channel = 'shared') = (invitation_delivery = 'shared')),
    -- The target of the events' foreign key: an event names its link's application.
    UNIQUE (organization_id, business_unit_id, job_id, application_id, candidate_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id, application_id)
        REFERENCES applications (organization_id, business_unit_id, job_id, id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id),
    -- Export and erasure find links by candidate: it is the application's own.
    CONSTRAINT scheduling_links_candidate_of_application
    FOREIGN KEY (organization_id, business_unit_id, candidate_id, application_id)
        REFERENCES applications (organization_id, business_unit_id, candidate_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id, stage_id)
        REFERENCES pipeline_stages (organization_id, business_unit_id, job_id, id),
    FOREIGN KEY (organization_id, business_unit_id, pool_id)
        REFERENCES interviewer_pools (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, interviewer_user_id)
        REFERENCES users (organization_id, id)
);

-- One open link per application and stage.
CREATE UNIQUE INDEX scheduling_links_open_stage_idx
    ON scheduling_links (application_id, stage_id) WHERE status IN ('open', 'booked');
CREATE INDEX scheduling_links_application_idx
    ON scheduling_links (organization_id, business_unit_id, application_id, created_at DESC, id DESC);
CREATE INDEX scheduling_links_candidate_idx
    ON scheduling_links (organization_id, business_unit_id, candidate_id);
-- The expiry sweep, one organization at a time.
CREATE INDEX scheduling_links_sweep_idx
    ON scheduling_links (organization_id, status, expires_at) WHERE status IN ('open', 'booked');

CREATE TABLE scheduled_events (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    application_id uuid NOT NULL,
    link_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    interviewer_user_id uuid NOT NULL,
    pool_id uuid,
    -- Informational: every provider operation is fenced to the identity copied below.
    connection_id uuid,
    provider text NOT NULL CHECK (provider IN ('google', 'microsoft')),
    provider_account_id text NOT NULL
        CHECK (char_length(provider_account_id) BETWEEN 1 AND 512),
    starts_at timestamptz NOT NULL,
    ends_at timestamptz NOT NULL,
    -- [starts_at, ends_at + the interviewer's buffer at booking).
    blocked_range tstzrange NOT NULL,
    interviewer_time_zone text NOT NULL
        CHECK (char_length(interviewer_time_zone) BETWEEN 1 AND 64),
    -- Null only after the candidate's erasure.
    candidate_time_zone text CHECK (char_length(candidate_time_zone) BETWEEN 1 AND 64),
    status text NOT NULL CHECK (status IN ('confirmed', 'cancelled')),
    cancel_reason text
        CHECK (cancel_reason IN ('candidate', 'rescheduled', 'staff', 'candidate_erased')),
    calendar_sync text NOT NULL
        CHECK (calendar_sync IN ('pending', 'sending', 'synced', 'failed')),
    sync_operation text NOT NULL CHECK (sync_operation IN ('create', 'delete', 'purge')),
    sync_generation integer NOT NULL DEFAULT 1 CHECK (sync_generation >= 1),
    sync_claimed_until timestamptz,
    sync_claim_token uuid,
    sync_attempts integer NOT NULL DEFAULT 0 CHECK (sync_attempts BETWEEN 0 AND 5),
    calendar_sync_reason text,
    purge_requested_at timestamptz,
    provider_event_id text CHECK (char_length(provider_event_id) BETWEEN 1 AND 1024),
    video_url text CHECK (video_url LIKE 'https://%' AND char_length(video_url) <= 2048),
    reminder_channel text NOT NULL
        CHECK (reminder_channel IN ('email', 'whatsapp', 'sms', 'none')),
    -- Keyed digest of the number the choice is bound to, never the number.
    reminder_destination bytea CHECK (octet_length(reminder_destination) = 32),
    confirmation_channel text CHECK (confirmation_channel IN ('email', 'whatsapp', 'sms')),
    confirmation_delivery text NOT NULL
        CHECK (confirmation_delivery IN ('pending', 'sending', 'sent', 'failed', 'skipped')),
    confirmation_claimed_until timestamptz,
    confirmation_claim_token uuid,
    confirmation_attempts integer NOT NULL DEFAULT 0
        CHECK (confirmation_attempts BETWEEN 0 AND 5),
    booked_at timestamptz NOT NULL,
    cancelled_at timestamptz,
    candidate_notified boolean NOT NULL DEFAULT true,
    -- A start on the 15-minute grid of UTC, and 15 to 240 minutes in quarter hours.
    CHECK (starts_at = date_bin('15 minutes', starts_at, TIMESTAMPTZ '2000-01-01 00:00:00+00')),
    CHECK (ends_at = date_bin('15 minutes', ends_at, TIMESTAMPTZ '2000-01-01 00:00:00+00')
           AND ends_at > starts_at AND ends_at - starts_at <= INTERVAL '240 minutes'),
    CHECK ((lower_inc(blocked_range) AND NOT upper_inc(blocked_range)
            AND lower(blocked_range) = starts_at
            AND upper(blocked_range) >= ends_at
            AND upper(blocked_range) <= ends_at + INTERVAL '120 minutes') IS TRUE),
    CHECK ((status = 'cancelled') = (cancel_reason IS NOT NULL)),
    CHECK ((status = 'cancelled') = (cancelled_at IS NOT NULL)),
    CHECK (CASE calendar_sync
               WHEN 'failed' THEN
                   (calendar_sync_reason
                    IN ('no_credential', 'access_revoked', 'provider_error')) IS TRUE
               WHEN 'synced' THEN
                   calendar_sync_reason IS NULL
                   OR calendar_sync_reason IN ('conflict', 'unverified')
               ELSE calendar_sync_reason IS NULL
           END),
    CHECK (confirmation_delivery NOT IN ('pending', 'skipped') OR confirmation_channel IS NULL),
    CHECK (confirmation_delivery <> 'sent' OR confirmation_channel IS NOT NULL),
    CHECK (reminder_destination IS NULL OR reminder_channel IN ('whatsapp', 'sms')),
    UNIQUE (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id, application_id)
        REFERENCES applications (organization_id, business_unit_id, job_id, id),
    CONSTRAINT scheduled_events_link_of_application
    FOREIGN KEY (organization_id, business_unit_id, job_id, application_id, candidate_id, link_id)
        REFERENCES scheduling_links
            (organization_id, business_unit_id, job_id, application_id, candidate_id, id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, interviewer_user_id)
        REFERENCES users (organization_id, id),
    FOREIGN KEY (organization_id, business_unit_id, pool_id)
        REFERENCES interviewer_pools (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, connection_id)
        REFERENCES calendar_connections (organization_id, id)
        ON DELETE SET NULL (connection_id),
    -- The backstops of the interviewer lock: no two confirmed interviews of one interviewer,
    -- nor of one real calendar, hold the same instant.
    CONSTRAINT scheduled_events_interviewer_overlap EXCLUDE USING gist (
        organization_id WITH =, interviewer_user_id WITH =, blocked_range WITH &&)
        WHERE (status = 'confirmed'),
    CONSTRAINT scheduled_events_calendar_overlap EXCLUDE USING gist (
        organization_id WITH =, provider WITH =, provider_account_id WITH =,
        blocked_range WITH &&)
        WHERE (status = 'confirmed')
);

-- One live booking per link.
CREATE UNIQUE INDEX scheduled_events_live_link_idx
    ON scheduled_events (link_id) WHERE status = 'confirmed';
-- The overlap check and the daily cap.
CREATE INDEX scheduled_events_interviewer_idx
    ON scheduled_events (organization_id, interviewer_user_id, starts_at)
    WHERE status = 'confirmed';
CREATE INDEX scheduled_events_application_idx
    ON scheduled_events (organization_id, business_unit_id, application_id, starts_at DESC, id DESC);
CREATE INDEX scheduled_events_link_idx
    ON scheduled_events (organization_id, link_id);
CREATE INDEX scheduled_events_candidate_idx
    ON scheduled_events (organization_id, business_unit_id, candidate_id);
-- A removed connection nulls its events' reference.
CREATE INDEX scheduled_events_connection_idx
    ON scheduled_events (organization_id, connection_id) WHERE connection_id IS NOT NULL;

CREATE TABLE scheduled_event_reminders (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid NOT NULL,
    event_id uuid NOT NULL,
    recipient text NOT NULL CHECK (recipient IN ('candidate', 'interviewer')),
    offset_kind text NOT NULL CHECK (offset_kind IN ('24h', '1h')),
    channel text NOT NULL CHECK (channel IN ('email', 'whatsapp', 'sms', 'none')),
    due_at timestamptz NOT NULL,
    status text NOT NULL CHECK (status IN ('pending', 'sending', 'sent', 'skipped', 'failed')),
    claimed_until timestamptz,
    claim_token uuid,
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts BETWEEN 0 AND 5),
    outcome_code text CHECK (outcome_code IN (
        'event_cancelled', 'too_late', 'candidate_erased', 'no_address', 'no_channel',
        'suppressed_fallback_email', 'channel_unavailable_fallback_email',
        'destination_changed_fallback_email', 'access_revoked', 'send_failed')),
    sent_at timestamptz,
    CHECK (recipient = 'candidate' OR channel = 'email'),
    UNIQUE (event_id, recipient, offset_kind),
    FOREIGN KEY (organization_id, business_unit_id, event_id)
        REFERENCES scheduled_events (organization_id, business_unit_id, id)
);

CREATE INDEX scheduled_event_reminders_event_idx
    ON scheduled_event_reminders (organization_id, event_id);

DO $$
DECLARE
    tenant_table text;
BEGIN
    FOREACH tenant_table IN ARRAY ARRAY[
        'scheduling_links', 'scheduled_events', 'scheduled_event_reminders'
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
