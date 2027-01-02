-- A short lease serializes deliveries without holding locks across the provider call.
ALTER TABLE interviews
    ADD COLUMN opt_out_notice_lease_until timestamptz,
    ADD COLUMN opt_out_notice_sent_at timestamptz,
    ADD CHECK (opt_out_notice_lease_until IS NULL OR opt_out_notice_sent_at IS NULL);
