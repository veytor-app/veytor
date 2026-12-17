-- Candidate identity keys (ADR 0010 sections 1, 3 and 6, consent spec I1).
--
-- A candidate who is not anonymized has a name and at least one key: email, phone, person tax
-- ID (a kind and a keyed digest, never the value) or LinkedIn profile URL. Each key is unique per
-- business unit among candidates that are not anonymized.
SET LOCAL talvoro.system_access = 'on';

-- The phone column was never unique. A unit that already holds one number on two candidates needs
-- staff to decide which record keeps it, so the migration stops and names the unit and the count,
-- never a number. To find the rows, group the unit's non-anonymized candidates by `phone`:
--   SELECT phone, count(*) FROM candidates
--   WHERE business_unit_id = '<unit>' AND anonymized_at IS NULL AND phone IS NOT NULL
--   GROUP BY phone HAVING count(*) > 1;
-- then clear or correct the phone on all but one of them and run the migration again.
DO $$
DECLARE
    duplicated record;
BEGIN
    SELECT business_unit_id, sum(holders) AS candidates
    INTO duplicated
    FROM (
        SELECT business_unit_id, count(*) AS holders
        FROM candidates
        WHERE anonymized_at IS NULL AND phone IS NOT NULL
        GROUP BY organization_id, business_unit_id, phone
        HAVING count(*) > 1
    ) shared
    GROUP BY business_unit_id
    ORDER BY business_unit_id
    LIMIT 1;
    IF FOUND THEN
        RAISE EXCEPTION 'business unit % holds a phone number on % candidates that share it; make each phone unique in the unit and migrate again',
            duplicated.business_unit_id, duplicated.candidates
            USING ERRCODE = 'unique_violation';
    END IF;
END
$$;

ALTER TABLE candidates
    ADD COLUMN tax_id_kind text
        CHECK (tax_id_kind IS NULL OR tax_id_kind ~ '^[a-z][a-z0-9_]{0,31}$'),
    ADD COLUMN tax_id_digest bytea
        CHECK (tax_id_digest IS NULL OR octet_length(tax_id_digest) = 32),
    -- The canonical form https://www.linkedin.com/in/<slug>; the slug is 3 to 100 letters,
    -- digits and hyphens, lowercased.
    ADD COLUMN linkedin_url text
        CHECK (linkedin_url IS NULL
               OR (linkedin_url ~ '^https://www\.linkedin\.com/in/[^/?#%[:space:][:cntrl:]]{3,100}$'
                   AND linkedin_url = lower(linkedin_url)));

-- The kind and the digest are set and cleared together.
ALTER TABLE candidates
    ADD CONSTRAINT candidates_tax_id_pair CHECK ((tax_id_kind IS NULL) = (tax_id_digest IS NULL));

-- The identity rule replaces "a live candidate has an email" (unnamed table check of the first
-- candidates migration).
DO $$
DECLARE
    old_check name;
BEGIN
    FOR old_check IN
        SELECT conname FROM pg_constraint
        WHERE conrelid = 'candidates'::regclass AND contype = 'c'
          AND pg_get_constraintdef(oid) LIKE '%anonymized_at IS NOT NULL%'
          AND pg_get_constraintdef(oid) LIKE '%email IS NOT NULL%'
          AND pg_get_constraintdef(oid) NOT LIKE '%tax_id_digest%'
    LOOP
        EXECUTE format('ALTER TABLE candidates DROP CONSTRAINT %I', old_check);
    END LOOP;
END
$$;

ALTER TABLE candidates
    ADD CONSTRAINT candidates_identity_check
        CHECK (anonymized_at IS NOT NULL
               OR (full_name IS NOT NULL
                   AND (email IS NOT NULL OR phone IS NOT NULL
                        OR tax_id_digest IS NOT NULL OR linkedin_url IS NOT NULL))),
    -- Erasure nulls every personal column in the statement that sets `anonymized_at`; this makes
    -- that guarantee durable.
    ADD CONSTRAINT candidates_anonymized_check
        CHECK (anonymized_at IS NULL
               OR (full_name IS NULL AND email IS NULL AND phone IS NULL
                   AND tax_id_digest IS NULL AND linkedin_url IS NULL));

CREATE UNIQUE INDEX candidates_unit_phone_idx
    ON candidates (organization_id, business_unit_id, phone) WHERE anonymized_at IS NULL;
CREATE UNIQUE INDEX candidates_unit_tax_id_idx
    ON candidates (organization_id, business_unit_id, tax_id_digest) WHERE anonymized_at IS NULL;
CREATE UNIQUE INDEX candidates_unit_linkedin_idx
    ON candidates (organization_id, business_unit_id, linkedin_url) WHERE anonymized_at IS NULL;

-- The key check of ADR 0010 section 2: one row, written by the first start of any process that
-- computes an identity digest and compared by every later start. It holds a keyed digest of a
-- constant, never the key. The table has no organization: it is the installation's.
CREATE TABLE identity_key_check (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    check_value bytea NOT NULL CHECK (octet_length(check_value) = 32),
    created_at timestamptz NOT NULL DEFAULT now()
);

-- Portal links and sessions are bound to the key they proved, by a keyed digest (ADR 0010
-- section 6), replacing the unkeyed `email_sha256` of the interim email binding. The credentials
-- open at this moment are deleted: a session lives at most its absolute expiry anyway, and a
-- credential without the new binding must not outlive the migration. Wait for in-flight issuers
-- first; redemption also takes links before sessions.
LOCK TABLE portal_links, portal_sessions IN ACCESS EXCLUSIVE MODE;
DELETE FROM portal_links;
DELETE FROM portal_sessions;

ALTER TABLE portal_links
    DROP COLUMN email_sha256,
    ADD COLUMN proof_kind text NOT NULL CHECK (proof_kind IN ('email', 'phone')),
    ADD COLUMN proof_key_digest bytea NOT NULL CHECK (octet_length(proof_key_digest) = 32);
ALTER TABLE portal_sessions
    DROP COLUMN email_sha256,
    ADD COLUMN proof_kind text NOT NULL CHECK (proof_kind IN ('email', 'phone')),
    ADD COLUMN proof_key_digest bytea NOT NULL CHECK (octet_length(proof_key_digest) = 32);
