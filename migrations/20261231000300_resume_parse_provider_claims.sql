-- The claims of a parse that may have reached the AI provider. `attempt` cannot bound the paid
-- calls: consent waits and purge resets raise it too.
ALTER TABLE resume_parses
    ADD COLUMN provider_claims integer NOT NULL DEFAULT 0 CHECK (provider_claims >= 0);
