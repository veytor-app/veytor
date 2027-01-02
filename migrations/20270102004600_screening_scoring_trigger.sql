-- A scoring dispatch spends its counted trigger even if its worker loses the lease.
ALTER TABLE messaging_sessions ADD COLUMN scoring_trigger_id uuid;
