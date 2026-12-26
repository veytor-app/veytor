-- One digest of a received message's sender and files, so that another message under the same
-- Message-ID is refused after the documents are rejected. Older receipts have none.
ALTER TABLE inbound_email_receipts
    ADD COLUMN content_digest bytea CHECK (octet_length(content_digest) = 32);
