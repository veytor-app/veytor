-- Requests that wait for an identity check, and the requests staff record (consent and privacy
-- spec §7.5, §7.11; ADR 0010 section 5 and 7).

ALTER TABLE privacy_requests DROP CONSTRAINT privacy_requests_status_check;
ALTER TABLE privacy_requests ADD CONSTRAINT privacy_requests_status_check
    CHECK (status IN ('awaiting_identity_check', 'open', 'scheduled', 'completed', 'rejected'));

ALTER TABLE privacy_requests
    -- How a request staff recorded arrived; null for a request the candidate filed.
    ADD COLUMN received_via text CHECK (received_via IN ('in_person', 'phone_call', 'letter', 'other')),
    -- The user who stated that they checked the person's identity.
    ADD COLUMN identity_checked_by uuid,
    -- How a request left `awaiting_identity_check`, or how a recorded request was checked.
    ADD COLUMN identity_confirmed_via text CHECK (identity_confirmed_via IN ('staff_check', 'email_link')),
    -- The `candidates.phone_revision` a statement that named the phone was bound to. Null when
    -- the statement named no phone (ATS-008 S3 reads it).
    ADD COLUMN identity_checked_phone_revision integer,
    ADD FOREIGN KEY (organization_id, identity_checked_by) REFERENCES users (organization_id, id),
    ADD CHECK (received_via IS NULL OR requested_by = 'staff'),
    ADD CHECK (status <> 'awaiting_identity_check'
               OR (kind IN ('export', 'erasure') AND requested_by = 'candidate'
                   AND identity_confirmed_via IS NULL)),
    ADD CHECK (identity_confirmed_via IS DISTINCT FROM 'staff_check' OR identity_checked_by IS NOT NULL),
    ADD CHECK (identity_checked_phone_revision IS NULL OR identity_checked_by IS NOT NULL);

CREATE INDEX privacy_requests_awaiting_idx
    ON privacy_requests (organization_id, business_unit_id, created_at)
    WHERE status = 'awaiting_identity_check';
