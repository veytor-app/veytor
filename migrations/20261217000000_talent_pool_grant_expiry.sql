-- A granted `talent_pool` row must carry an expiry
-- (docs/specs/consent-privacy-and-ai-audit.md §7.4: for `talent_pool` the grant sets
-- `expires_at`; §6.4 retention; ADR 0004). The writer always sets one
-- (`privacy::consents::grant_expiry`), but until now the schema allowed a null, and a null was
-- read as "no expiry", keeping the candidate out of the retention sweep indefinitely.
--
-- Existing null rows cannot be repaired in place: the ledger is append-only. Instead of
-- deriving a deadline the schema cannot know (the validity lives in the Country Packs), this
-- migration refuses to run while such a row exists, so the deployment stops with the reason
-- instead of silently keeping the data past the noticed period.

DO $$
DECLARE
    null_grants bigint;
BEGIN
    PERFORM set_config('talvoro.system_access', 'on', true);
    SELECT count(*) INTO null_grants
    FROM privacy_consents
    WHERE purpose = 'talent_pool' AND action = 'granted' AND expires_at IS NULL;
    IF null_grants > 0 THEN
        RAISE EXCEPTION 'privacy_consents holds % granted talent_pool row(s) with a null expires_at; resolve them before forbidding a null expiry (the consent ledger is append-only)', null_grants
            USING ERRCODE = 'check_violation';
    END IF;
END
$$;

ALTER TABLE privacy_consents
    ADD CONSTRAINT privacy_consents_talent_pool_grant_expiry
    CHECK (purpose <> 'talent_pool' OR action <> 'granted' OR expires_at IS NOT NULL);
