-- Async screening §7.10 and ADR 0018 A3. A pending key survives erasure and opt-out
-- until the upload is accounted for. A transcription deadline is a single-use claim.
ALTER TABLE messaging_messages
    ADD COLUMN media_ref bytea,
    ADD COLUMN media_object_key text,
    ADD COLUMN media_upload_state text CHECK (media_upload_state IN ('pending', 'confirmed')),
    ADD COLUMN media_upload_start_by timestamptz,
    -- A replacement can confirm while an earlier request is still writing the same key.
    ADD COLUMN media_upload_until timestamptz,
    ADD COLUMN media_sha256 bytea CHECK (octet_length(media_sha256) = 32),
    ADD COLUMN media_bytes integer CHECK (media_bytes BETWEEN 1 AND 16777216),
    ADD COLUMN media_seconds bigint CHECK (media_seconds BETWEEN 0 AND 4294967295),
    ADD COLUMN transcript text,
    ADD COLUMN transcript_status text CHECK (transcript_status IN
        ('pending', 'done', 'skipped_no_consent', 'too_long', 'failed', 'withdrawn')),
    ADD COLUMN transcription_deadline timestamptz,
    ADD COLUMN withdrawn_before_attempt boolean NOT NULL DEFAULT false,
    ADD CHECK ((media_object_key IS NULL) = (media_upload_state IS NULL)),
    ADD CHECK ((media_upload_start_by IS NOT NULL) = (media_upload_state IS NOT DISTINCT FROM 'pending')),
    ADD CHECK (media_upload_until IS NULL OR media_object_key IS NOT NULL),
    ADD CHECK (media_object_key IS NULL OR
        (media_sha256 IS NOT NULL AND media_bytes IS NOT NULL AND media_seconds IS NOT NULL)),
    ADD CHECK (media_ref IS NULL OR (direction = 'inbound' AND content_kind = 'audio' AND (held OR counted))),
    ADD CHECK (transcript_status IS NULL OR (direction = 'inbound' AND content_kind = 'audio')),
    ADD CHECK ((transcript IS NOT NULL) = (transcript_status IS NOT DISTINCT FROM 'done')),
    ADD CHECK (transcription_deadline IS NULL OR
        (transcript_status IS NOT DISTINCT FROM 'pending' AND media_upload_state IS NOT DISTINCT FROM 'confirmed'));

CREATE INDEX messaging_messages_uploads_idx
    ON messaging_messages (organization_id, media_upload_start_by)
    WHERE media_upload_state = 'pending';
CREATE INDEX messaging_messages_transcriptions_idx
    ON messaging_messages (organization_id, transcription_deadline)
    WHERE transcription_deadline IS NOT NULL;
