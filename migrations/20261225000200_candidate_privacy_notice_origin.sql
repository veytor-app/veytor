-- Bind the delivery origin to the candidate notice attempt. Legacy attempts with no origin
-- stay pending for staff instead of using the origin of whichever worker claims them.
ALTER TABLE candidates
    ADD COLUMN privacy_notice_attempt_origin text,
    ADD CONSTRAINT candidates_privacy_notice_attempt_origin_shape
        CHECK (privacy_notice_attempt_origin IS NULL OR privacy_notice_attempt_id IS NOT NULL);
