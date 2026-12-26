-- The email about a resolved review or dispute request is owed like the others (consent and
-- privacy spec §7.3, §7.9): written in the transaction that resolves the request, and claimed
-- for its one send. A request has one intent at a time, so resolving it drops the confirmation
-- it still owes.
ALTER TABLE portal_email_intents
    DROP CONSTRAINT portal_email_intents_kind_check,
    ADD CONSTRAINT portal_email_intents_kind_check
        CHECK (kind IN ('sign_in_link', 'request_confirmation', 'request_resolution'));
