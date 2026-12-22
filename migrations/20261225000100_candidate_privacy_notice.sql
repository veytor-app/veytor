-- The privacy notice outcome of a candidate (consent and privacy spec §5.1, §7.12, ADR 0010 §7),
-- for the email channel: the notice has an outcome, always.
--
--   pending      an email delivery attempt not yet accepted by the provider (the first one at
--                creation included), or a notice reopened by a correction of the covered address
--   sent         accepted by the provider; the covered address says which address it went to
--   ambiguous    an email send that may or may not have reached the person; never retried, staff
--                give the notice another way
--   undelivered  no address (`no_address`) or no channel for the address (`channel_unavailable`)
--   recorded     staff recorded that the notice was given outside Veytor
--
-- The covered address and the attempt hold keyed digests (ADR 0010 §2), never an address, and no
-- route, log line or audit row returns them.
SET LOCAL talvoro.system_access = 'on';

ALTER TABLE candidates
    ADD COLUMN privacy_notice_status text
        CHECK (privacy_notice_status IN ('pending', 'sent', 'ambiguous', 'undelivered', 'recorded')),
    ADD COLUMN privacy_notice_outcome text
        CHECK (privacy_notice_outcome IN ('email', 'phone', 'no_address', 'channel_unavailable',
                                          'in_person', 'phone_call', 'letter', 'other')),
    -- The legal deadline: `created_at` plus 30 days. A correction that reopens the notice never
    -- moves it.
    ADD COLUMN privacy_notice_due_at timestamptz,
    -- When the notice was sent, or the date staff recorded that it was given.
    ADD COLUMN privacy_notice_at timestamptz,
    ADD COLUMN privacy_notice_address_kind text
        CHECK (privacy_notice_address_kind IN ('email', 'phone')),
    ADD COLUMN privacy_notice_address_digest bytea
        CHECK (octet_length(privacy_notice_address_digest) = 32),
    ADD COLUMN privacy_notice_reopened_at timestamptz,
    -- Only the upgrade marks legacy candidates whose previous delivery cannot be verified.
    ADD COLUMN privacy_notice_legacy_redelivery boolean NOT NULL DEFAULT false,
    -- The email delivery attempt and the email it is for.
    ADD COLUMN privacy_notice_attempt_id uuid,
    ADD COLUMN privacy_notice_attempt_digest bytea
        CHECK (octet_length(privacy_notice_attempt_digest) = 32),
    -- The exclusive claim of the attempt, committed before the provider is called: a second
    -- dispatcher of the same attempt finds it and makes no call.
    ADD COLUMN privacy_notice_claim_id uuid,
    ADD COLUMN privacy_notice_claimed_at timestamptz;

ALTER TABLE candidates
    ADD CONSTRAINT candidates_privacy_notice_shape CHECK (
        -- No status, nothing else.
        (privacy_notice_status IS NOT NULL
         OR (privacy_notice_outcome IS NULL AND privacy_notice_due_at IS NULL
             AND privacy_notice_at IS NULL AND privacy_notice_address_kind IS NULL
             AND privacy_notice_address_digest IS NULL AND privacy_notice_reopened_at IS NULL
             AND privacy_notice_attempt_id IS NULL AND privacy_notice_attempt_digest IS NULL
             AND privacy_notice_claim_id IS NULL AND privacy_notice_claimed_at IS NULL))
        -- A notice is never `sent` without its covered address, and no other status has one.
        AND ((privacy_notice_status = 'sent') = (privacy_notice_address_kind IS NOT NULL))
        AND ((privacy_notice_address_kind IS NULL) = (privacy_notice_address_digest IS NULL))
        -- The attempt and its address are set together, and only while a send can still happen
        -- or be uncertain.
        AND ((privacy_notice_attempt_id IS NULL) = (privacy_notice_attempt_digest IS NULL))
        AND (privacy_notice_attempt_id IS NULL
             OR privacy_notice_status IN ('pending', 'ambiguous'))
        AND ((privacy_notice_claim_id IS NULL) = (privacy_notice_claimed_at IS NULL))
        AND (privacy_notice_claim_id IS NULL OR privacy_notice_attempt_id IS NOT NULL)
        AND (NOT privacy_notice_legacy_redelivery
             OR (privacy_notice_status IS NOT DISTINCT FROM 'pending'
                 AND privacy_notice_attempt_id IS NULL))
    );

-- Erasure nulls every column in the statement that sets `anonymized_at`; the check makes that
-- guarantee durable for the notice columns too.
ALTER TABLE candidates DROP CONSTRAINT candidates_anonymized_check;
ALTER TABLE candidates
    ADD CONSTRAINT candidates_anonymized_check
        CHECK (anonymized_at IS NULL
               OR (full_name IS NULL AND email IS NULL AND phone IS NULL
                   AND tax_id_digest IS NULL AND linkedin_url IS NULL
                   AND privacy_notice_status IS NULL));

-- Candidates that exist at the upgrade got their notice by email when they were created, but
-- nothing recorded to which address: a corrected email could have left it with a mailbox the
-- person no longer holds. They read `pending` with no covered address and no attempt, the same
-- as a notice that was never given: the daily sweep gives it to the current email when the
-- deployment configures a recovery origin,
-- and `privacy_notice_due_at` stays the original one (creation plus 30 days).
UPDATE candidates
SET privacy_notice_status = 'pending',
    privacy_notice_legacy_redelivery = true,
    privacy_notice_due_at = created_at + interval '30 days'
WHERE anonymized_at IS NULL;

-- The sweep and the staff list look for the notices still owed.
CREATE INDEX candidates_privacy_notice_pending_idx
    ON candidates (organization_id, privacy_notice_due_at)
    WHERE privacy_notice_status IN ('pending', 'ambiguous', 'undelivered');
