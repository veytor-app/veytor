-- Postal codes for distance (resume-parsing-matching-and-explainability §§5.2 and 6.5). Each is
-- stored in the normalized form of its Country Pack; the application normalizes, this bounds.

-- Candidate PII: masked for a client reviewer and cleared by anonymization.
ALTER TABLE candidates
    ADD COLUMN postal_code text CHECK (char_length(postal_code) BETWEEN 1 AND 16);

-- A content field of the job, editable while it is a draft.
ALTER TABLE jobs
    ADD COLUMN location_postal_code text
        CHECK (char_length(location_postal_code) BETWEEN 1 AND 16);
