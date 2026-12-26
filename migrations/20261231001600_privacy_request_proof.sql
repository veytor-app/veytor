-- The key that the portal session filing a review or dispute request had proved (resume matching
-- spec sections 4 and 7.10): the request is read by the candidate and their export only while
-- they hold that key. Rows filed before these columns exist carry none and are withheld.
ALTER TABLE privacy_requests
    ADD COLUMN proof_kind text CHECK (proof_kind IN ('email', 'phone')),
    ADD COLUMN proof_key_digest bytea CHECK (octet_length(proof_key_digest) = 32),
    ADD CONSTRAINT privacy_requests_proof_pair
        CHECK ((proof_kind IS NULL) = (proof_key_digest IS NULL));
