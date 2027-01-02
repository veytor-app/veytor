-- The interview needs a recording's digest. The room stores it with the attempt, and copies
-- it when the final state attaches that attempt's recording to the interview.
ALTER TABLE interview_attempts
    ADD COLUMN recording_sha256 bytea CHECK (octet_length(recording_sha256) = 32),
    ADD CHECK (num_nulls(recording_object_key, recording_size_bytes, recording_sha256) IN (0, 3));
