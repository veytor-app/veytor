-- Interview scheduling: preferences, calendar connections, connect requests, and interviewer
-- pools (docs/specs/interview-scheduling.md §5.1 to §5.4, ADR 0023 A2).

-- One row per user who set them.
CREATE TABLE scheduling_preferences (
    organization_id uuid NOT NULL REFERENCES organizations (id),
    user_id uuid NOT NULL,
    time_zone text NOT NULL CHECK (char_length(time_zone) BETWEEN 1 AND 64),
    weekly_hours jsonb NOT NULL CHECK (jsonb_typeof(weekly_hours) = 'object'),
    buffer_minutes smallint NOT NULL DEFAULT 15
        CHECK (buffer_minutes BETWEEN 0 AND 120 AND buffer_minutes % 5 = 0),
    daily_cap smallint NOT NULL DEFAULT 3 CHECK (daily_cap BETWEEN 1 AND 20),
    revision bigint NOT NULL CHECK (revision >= 1),
    updated_at timestamptz NOT NULL,
    PRIMARY KEY (organization_id, user_id),
    FOREIGN KEY (organization_id, user_id) REFERENCES users (organization_id, id)
);

CREATE TABLE calendar_connections (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    user_id uuid NOT NULL,
    -- 'fake' is the provider of test builds; the API never accepts it from a caller.
    provider text NOT NULL CHECK (provider IN ('google', 'microsoft', 'fake')),
    provider_account_id text NOT NULL
        CHECK (char_length(provider_account_id) BETWEEN 1 AND 512),
    -- A label the provider reports, never an identity.
    account_email text CHECK (char_length(account_email) BETWEEN 1 AND 320),
    -- Encrypted (ADR 0003 §6).
    refresh_token bytea NOT NULL,
    granted_scopes text[] NOT NULL,
    status text NOT NULL CHECK (status IN ('active', 'needs_reconnect')),
    status_reason text CHECK (status_reason IN ('token_revoked', 'scope_missing')),
    revision bigint NOT NULL CHECK (revision >= 1),
    -- Raised by every write of the stored token.
    token_version bigint NOT NULL CHECK (token_version >= 1),
    last_used_at timestamptz,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    UNIQUE (organization_id, user_id),
    UNIQUE (organization_id, id),
    CHECK ((status = 'needs_reconnect') = (status_reason IS NOT NULL)),
    FOREIGN KEY (organization_id, user_id) REFERENCES users (organization_id, id)
);

-- One active connection per real calendar account in an organization.
CREATE UNIQUE INDEX calendar_connections_active_account_idx
    ON calendar_connections (organization_id, provider, provider_account_id)
    WHERE status = 'active';
-- A disconnect asks whether any organization still holds the account (ADR 0023 A1).
CREATE INDEX calendar_connections_account_idx
    ON calendar_connections (provider, provider_account_id);

ALTER TABLE sessions ADD CONSTRAINT sessions_organization_key UNIQUE (organization_id, id);

-- One single-use authorization request. A sign-out deletes it with its session.
CREATE TABLE calendar_oauth_requests (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    user_id uuid NOT NULL,
    session_id uuid NOT NULL,
    provider text NOT NULL CHECK (provider IN ('google', 'microsoft', 'fake')),
    -- SHA-256 of the cookie value.
    lookup_key bytea NOT NULL UNIQUE CHECK (octet_length(lookup_key) = 32),
    -- The PKCE verifier, encrypted (ADR 0003 §6).
    code_verifier bytea NOT NULL,
    -- The connection's revision at authorize; null when there was none.
    connection_revision bigint CHECK (connection_revision >= 1),
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    used_at timestamptz,
    CHECK (expires_at = created_at + interval '10 minutes'),
    FOREIGN KEY (organization_id, user_id) REFERENCES users (organization_id, id),
    FOREIGN KEY (organization_id, session_id)
        REFERENCES sessions (organization_id, id) ON DELETE CASCADE
);

CREATE INDEX calendar_oauth_requests_session_idx
    ON calendar_oauth_requests (organization_id, session_id);
CREATE INDEX calendar_oauth_requests_expires_at_idx ON calendar_oauth_requests (expires_at);

CREATE TABLE interviewer_pools (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid NOT NULL,
    -- Staff free text: never logged.
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 80 AND name = btrim(name)),
    allocation text NOT NULL CHECK (allocation IN ('round_robin', 'least_busy')),
    round_robin_cursor uuid,
    archived_at timestamptz,
    created_by jsonb NOT NULL CHECK (jsonb_typeof(created_by) = 'object'),
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    UNIQUE (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id)
        REFERENCES business_units (organization_id, id)
);

CREATE UNIQUE INDEX interviewer_pools_name_idx
    ON interviewer_pools (organization_id, business_unit_id, name)
    WHERE archived_at IS NULL;

CREATE TABLE interviewer_pool_members (
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid NOT NULL,
    pool_id uuid NOT NULL,
    user_id uuid NOT NULL,
    -- The round robin's rotation order, from 0.
    position smallint NOT NULL CHECK (position BETWEEN 0 AND 19),
    PRIMARY KEY (pool_id, user_id),
    UNIQUE (pool_id, position),
    FOREIGN KEY (organization_id, business_unit_id, pool_id)
        REFERENCES interviewer_pools (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, user_id) REFERENCES users (organization_id, id)
);

CREATE INDEX interviewer_pool_members_user_idx
    ON interviewer_pool_members (organization_id, user_id);

DO $$
DECLARE
    tenant_table text;
BEGIN
    FOREACH tenant_table IN ARRAY ARRAY[
        'scheduling_preferences', 'calendar_connections', 'calendar_oauth_requests',
        'interviewer_pools', 'interviewer_pool_members'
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
