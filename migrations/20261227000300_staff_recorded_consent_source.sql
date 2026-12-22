-- A withdrawal that staff recorded outside the portal (consent spec §7.11): the ledger's source
-- may be `staff_recorded`. There is no staff-recorded grant, so nothing else changes.
ALTER TABLE privacy_consents DROP CONSTRAINT privacy_consents_source_check;
ALTER TABLE privacy_consents ADD CONSTRAINT privacy_consents_source_check
    CHECK (source IN ('portal', 'staff_recorded'));
