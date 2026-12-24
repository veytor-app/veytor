-- The claims that count against a parse's limit (resume matching spec §6.1). `attempt` only
-- fences one run from the next and never goes down; `claims` is given back by a run that sent
-- nothing and starts again with a reset of the parse.
ALTER TABLE resume_parses ADD COLUMN claims integer NOT NULL DEFAULT 0 CHECK (claims >= 0);
