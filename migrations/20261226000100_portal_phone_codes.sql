-- Portal sign-in by one-time phone code (ADR 0010 sections 5 and 6, consent spec I3).
--
-- One table per concern of the code path. Every table has forced row-level security. Nothing here
-- holds a phone number: the tables hold keyed digests (ADR 0010 section 2) and counters only.
SET LOCAL talvoro.system_access = 'on';

-- One sequence orders every phone proof against every enrollment and against the last end of a
-- share of its number: a challenge's `issue_seq`, a candidate's `phone_enrollment_seq`, a number
-- mark's `touched_seq` and a share's `unshared_seq` all come from it.
CREATE SEQUENCE identity_order_seq AS bigint;

ALTER TABLE candidates
    -- The keyed digest of `phone` (ADR 0010 section 2, label `proof-key`). Written with the phone
    -- by every write that adds, changes or clears it; it lets the sending job and the finalization
    -- find the holders of a number without the number. Never returned by any route.
    ADD COLUMN phone_digest bytea CHECK (phone_digest IS NULL OR octet_length(phone_digest) = 32),
    ADD COLUMN phone_revision integer NOT NULL DEFAULT 0,
    ADD COLUMN phone_enrolled_at timestamptz,
    ADD COLUMN phone_enrollment_seq bigint,
    ADD CONSTRAINT candidates_phone_digest_pair CHECK ((phone IS NULL) = (phone_digest IS NULL)) NOT VALID,
    -- An enrollment names a phone and draws its place in the order together with its date.
    ADD CONSTRAINT candidates_phone_enrollment_check CHECK (
        (phone_enrolled_at IS NULL) = (phone_enrollment_seq IS NULL)
        AND (phone_enrolled_at IS NULL OR phone IS NOT NULL));

CREATE INDEX candidates_phone_digest_idx
    ON candidates (organization_id, phone_digest) WHERE anonymized_at IS NULL AND phone_digest IS NOT NULL;

-- One row per request, not per candidate (ADR 0010 section 5, Tables). The code is derived from the
-- id and the nonce under `IDENTITY_DIGEST_KEY` and never stored. No delivery state is in this row.
CREATE TABLE identity_challenges (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    purpose text NOT NULL CHECK (purpose IN ('portal_sign_in', 'submission_confirm', 'recovery')),
    -- A submission_confirm challenge names its submission (the career site spec's table).
    submission_id uuid,
    -- A recovery challenge names the one checked candidate (and so its business unit).
    business_unit_id uuid,
    candidate_id uuid,
    phone_digest bytea NOT NULL CHECK (octet_length(phone_digest) = 32),
    token_sha256 bytea NOT NULL UNIQUE CHECK (octet_length(token_sha256) = 32),
    code_nonce bytea NOT NULL CHECK (octet_length(code_nonce) = 16),
    issue_seq bigint NOT NULL DEFAULT nextval('identity_order_seq'),
    -- The language of the message, kept here because the sending job carries the id only.
    locale text NOT NULL CHECK (locale IN ('en-US', 'pt-BR')),
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    attempts smallint NOT NULL DEFAULT 0 CHECK (attempts BETWEEN 0 AND 5),
    verified_at timestamptz,
    used_at timestamptz,
    CHECK (expires_at > created_at),
    CHECK ((purpose = 'submission_confirm') = (submission_id IS NOT NULL)),
    CHECK ((purpose = 'recovery') = (candidate_id IS NOT NULL)),
    CHECK ((candidate_id IS NULL) = (business_unit_id IS NULL)),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id) ON DELETE CASCADE,
    UNIQUE (organization_id, id)
);
CREATE INDEX identity_challenges_expiry_idx ON identity_challenges (expires_at);
CREATE INDEX identity_challenges_candidate_idx
    ON identity_challenges (organization_id, business_unit_id, candidate_id, issue_seq)
    WHERE candidate_id IS NOT NULL;
CREATE INDEX identity_challenges_submission_idx
    ON identity_challenges (organization_id, submission_id) WHERE submission_id IS NOT NULL;

-- Written only by the sending job: the claim, the reservation and the outcome of one delivery.
CREATE TABLE identity_deliveries (
    challenge_id uuid PRIMARY KEY REFERENCES identity_challenges (id) ON DELETE CASCADE,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    delivery text NOT NULL CHECK (delivery IN
        ('pending', 'claimed', 'sent', 'ambiguous', 'failed', 'quota_exhausted')),
    claimed_at timestamptz,
    reserved_lane text CHECK (reserved_lane IN ('public', 'confirm', 'notice', 'recovery')),
    reserved_day date,
    send_attempts smallint NOT NULL DEFAULT 0 CHECK (send_attempts BETWEEN 0 AND 3),
    -- The attempt that passed its final checks and may call the provider: a durable dispatch
    -- authorization for that attempt. A claim whose worker stopped before it is not proof that a
    -- message was sent, so verification requires `dispatched_attempt = send_attempts`.
    dispatched_attempt smallint NOT NULL DEFAULT 0 CHECK (dispatched_attempt BETWEEN 0 AND 3),
    CHECK ((reserved_lane IS NULL) = (reserved_day IS NULL))
);
CREATE INDEX identity_deliveries_claimed_idx ON identity_deliveries (claimed_at)
    WHERE delivery = 'claimed';

-- Some record of a unit gained or lost a number at this point (ADR 0010 section 5, Tables).
CREATE TABLE identity_number_marks (
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid NOT NULL,
    phone_digest bytea NOT NULL CHECK (octet_length(phone_digest) = 32),
    touched_seq bigint NOT NULL,
    touched_at timestamptz NOT NULL,
    PRIMARY KEY (organization_id, business_unit_id, phone_digest),
    FOREIGN KEY (organization_id, business_unit_id)
        REFERENCES business_units (organization_id, id)
);
CREATE INDEX identity_number_marks_touched_idx ON identity_number_marks (touched_at);

-- The records that held the number when a code was sent: the set the code is good for.
CREATE TABLE identity_delivery_holders (
    challenge_id uuid NOT NULL REFERENCES identity_challenges (id) ON DELETE CASCADE,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    phone_revision integer NOT NULL,
    PRIMARY KEY (challenge_id, candidate_id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id) ON DELETE CASCADE
);
CREATE INDEX identity_delivery_holders_candidate_idx
    ON identity_delivery_holders (organization_id, candidate_id);

-- Written when a number that two or more candidates held loses a holder; deleted when no holder is
-- left. Holds a digest and a counter and nothing else.
CREATE TABLE identity_number_shares (
    organization_id uuid NOT NULL REFERENCES organizations (id),
    phone_digest bytea NOT NULL CHECK (octet_length(phone_digest) = 32),
    unshared_seq bigint NOT NULL,
    PRIMARY KEY (organization_id, phone_digest)
);

-- The two leaky buckets of a (organization, number, lane), independent of every challenge and of
-- every candidate: neither a purge nor an erasure resets them. A level is the number of tokens
-- left as of `updated_at`; the guess bucket holds 10 and refills 10 an hour, the issue bucket holds
-- 2 and refills 3 an hour. Every statement settles both levels to its own clock before it takes
-- a token, and a full row is deleted by the purge.
CREATE TABLE identity_phone_budget (
    organization_id uuid NOT NULL REFERENCES organizations (id),
    phone_digest bytea NOT NULL CHECK (octet_length(phone_digest) = 32),
    lane text NOT NULL CHECK (lane IN ('public', 'recovery', 'notice')),
    guess_tokens double precision NOT NULL CHECK (guess_tokens BETWEEN 0 AND 10),
    issue_tokens double precision NOT NULL CHECK (issue_tokens BETWEEN 0 AND 2),
    updated_at timestamptz NOT NULL,
    PRIMARY KEY (organization_id, phone_digest, lane)
);
CREATE INDEX identity_phone_budget_updated_idx ON identity_phone_budget (updated_at);

-- The billable sends of a number, one row per lane and UTC day. Only the delivery claim writes it.
CREATE TABLE identity_phone_sends (
    organization_id uuid NOT NULL REFERENCES organizations (id),
    phone_digest bytea NOT NULL CHECK (octet_length(phone_digest) = 32),
    lane text NOT NULL CHECK (lane IN ('public', 'recovery', 'notice')),
    day date NOT NULL,
    sends smallint NOT NULL DEFAULT 0 CHECK (sends >= 0),
    PRIMARY KEY (organization_id, phone_digest, lane, day)
);
CREATE INDEX identity_phone_sends_day_idx ON identity_phone_sends (day);

-- The daily send ceiling of an organization, split in lanes (ADR 0010 section 5, Lanes).
CREATE TABLE identity_send_quota (
    organization_id uuid NOT NULL REFERENCES organizations (id),
    day date NOT NULL,
    public_sent integer NOT NULL DEFAULT 0 CHECK (public_sent >= 0),
    confirm_sent integer NOT NULL DEFAULT 0 CHECK (confirm_sent >= 0),
    notice_sent integer NOT NULL DEFAULT 0 CHECK (notice_sent >= 0),
    recovery_sent integer NOT NULL DEFAULT 0 CHECK (recovery_sent >= 0),
    -- A staff raise of today's ceiling; it adds to the recovery allowance and to nothing else.
    recovery_raise integer NOT NULL DEFAULT 0 CHECK (recovery_raise >= 0),
    PRIMARY KEY (organization_id, day)
);

-- The per-organization ceiling; null means the default of 200 (ADR 0010 section 5).
ALTER TABLE organizations
    ADD COLUMN daily_code_send_ceiling integer
        CHECK (daily_code_send_ceiling IS NULL OR daily_code_send_ceiling BETWEEN 1 AND 100000);

-- A number several units hold: one selection per candidate, redeemed once.
CREATE TABLE identity_selections (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    challenge_id uuid NOT NULL REFERENCES identity_challenges (id),
    business_unit_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    phone_digest bytea NOT NULL CHECK (octet_length(phone_digest) = 32),
    token_sha256 bytea NOT NULL UNIQUE CHECK (octet_length(token_sha256) = 32),
    expires_at timestamptz NOT NULL,
    used_at timestamptz,
    FOREIGN KEY (organization_id, business_unit_id, candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id) ON DELETE CASCADE
);
CREATE INDEX identity_selections_challenge_idx ON identity_selections (challenge_id);
CREATE INDEX identity_selections_candidate_idx
    ON identity_selections (organization_id, candidate_id);
CREATE INDEX identity_selections_expiry_idx ON identity_selections (expires_at);

-- The only place that ties a proof's evidence ID to its challenge. It goes with the erasure of the
-- candidate and with every change of its phone.
CREATE TABLE identity_evidence_links (
    evidence_id text PRIMARY KEY
        CHECK (evidence_id ~ '^[A-Za-z0-9._-]{1,128}@[A-Za-z0-9.-]{1,253}$'),
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    challenge_id uuid NOT NULL REFERENCES identity_challenges (id) ON DELETE CASCADE,
    FOREIGN KEY (organization_id, business_unit_id, candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id) ON DELETE CASCADE
);
CREATE INDEX identity_evidence_links_candidate_idx
    ON identity_evidence_links (organization_id, candidate_id);
CREATE INDEX identity_evidence_links_challenge_idx ON identity_evidence_links (challenge_id);

-- What proof opened a portal session, and its place in the order of issuance (ADR 0010 section 5,
-- Enrollment). A session opened by a link has no issue_seq.
ALTER TABLE portal_sessions
    ADD COLUMN proof_method text NOT NULL DEFAULT 'email_link'
        CHECK (proof_method IN ('email_link', 'phone_code', 'recovery_code')),
    ADD COLUMN proof_issue_seq bigint,
    ADD CONSTRAINT portal_sessions_proof_issue_check
        CHECK ((proof_method = 'email_link') = (proof_issue_seq IS NULL));

DO $$
DECLARE
    tbl text;
BEGIN
    FOREACH tbl IN ARRAY ARRAY[
        'identity_challenges', 'identity_deliveries', 'identity_number_marks',
        'identity_delivery_holders', 'identity_number_shares', 'identity_phone_budget',
        'identity_phone_sends', 'identity_send_quota', 'identity_selections',
        'identity_evidence_links']
    LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', tbl);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', tbl);
        EXECUTE format(
            'CREATE POLICY tenant_isolation ON %I
                 USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
                 WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))',
            tbl);
    END LOOP;
END
$$;
