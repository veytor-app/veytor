-- The phone privacy notice (ADR 0010 section 7): one row per phone notice, so that the notice of a
-- candidate without an email has an outcome, always, and a durable deferral when the `notice` lane
-- of the send quota or the number's cap is full.
--
-- The row is not a challenge: it carries no code, it does not expire after 10 minutes, and it
-- lives until `due_at`, its CLAIM LIMIT. The notice's legal deadline is only
-- `candidates.privacy_notice_due_at`, which no correction moves. It holds the keyed digest of the
-- phone it was created for, never the number.
SET LOCAL talvoro.system_access = 'on';

CREATE TABLE privacy_notices (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    phone_digest bytea NOT NULL CHECK (octet_length(phone_digest) = 32),
    created_at timestamptz NOT NULL,
    due_at timestamptz NOT NULL,
    outcome text NOT NULL CHECK (outcome IN
        ('pending', 'sent', 'ambiguous', 'channel_unavailable', 'cancelled')),
    delivery text NOT NULL CHECK (delivery IN
        ('pending', 'claimed', 'sent', 'ambiguous', 'failed')),
    claimed_at timestamptz,
    reserved_lane text CHECK (reserved_lane = 'notice'),
    reserved_day date,
    send_attempts smallint NOT NULL DEFAULT 0 CHECK (send_attempts BETWEEN 0 AND 3),
    -- The attempt that passed its final check and may call the provider.
    dispatched_attempt smallint NOT NULL DEFAULT 0 CHECK (dispatched_attempt BETWEEN 0 AND 3),
    -- When the row left `pending`, for the purge.
    closed_at timestamptz,
    CHECK (due_at > created_at),
    CHECK ((reserved_lane IS NULL) = (reserved_day IS NULL)),
    CHECK ((outcome = 'pending') = (closed_at IS NULL)),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id) ON DELETE CASCADE
);

-- At most one open row per candidate.
CREATE UNIQUE INDEX privacy_notices_open_idx
    ON privacy_notices (organization_id, candidate_id) WHERE outcome = 'pending';
-- The sweep reads the open rows by their claim limit.
CREATE INDEX privacy_notices_due_idx
    ON privacy_notices (organization_id, due_at) WHERE outcome = 'pending';
CREATE INDEX privacy_notices_closed_idx
    ON privacy_notices (closed_at) WHERE closed_at IS NOT NULL;

ALTER TABLE privacy_notices ENABLE ROW LEVEL SECURITY;
ALTER TABLE privacy_notices FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON privacy_notices
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));
