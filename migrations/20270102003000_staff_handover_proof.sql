-- A staff handover binds the completed export to the phone checked for that request.
ALTER TABLE privacy_requests
    DROP CONSTRAINT privacy_requests_proof_kind_check,
    DROP CONSTRAINT privacy_requests_proof_pair,
    ADD COLUMN proof_phone_revision integer,
    ADD CONSTRAINT privacy_requests_proof_pair CHECK (
        CASE
            WHEN proof_kind IS NULL THEN
                proof_key_digest IS NULL AND proof_phone_revision IS NULL
            WHEN proof_kind IN ('email', 'phone') THEN
                requested_by = 'candidate' AND proof_key_digest IS NOT NULL
                AND proof_phone_revision IS NULL
            WHEN proof_kind = 'identity_check' THEN
                kind = 'export' AND status = 'completed' AND completed_at IS NOT NULL
                AND identity_confirmed_via IS NOT DISTINCT FROM 'staff_check'
                AND identity_checked_by IS NOT NULL AND identity_checked_phone_revision IS NOT NULL
                AND proof_phone_revision IS NOT NULL
                AND proof_phone_revision = identity_checked_phone_revision
                AND proof_key_digest IS NULL
            ELSE false
        END
    );
