-- Live pipeline events (pipeline-and-scorecards spec §7.10, ADR 0009 §2).
-- The outbox row is written in the change's own transaction; each API instance
-- polls it below the horizon and fans it out to the boards of its job.
CREATE TABLE pipeline_events (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    tx_id bigint NOT NULL DEFAULT (pg_current_xact_id()::text::bigint),
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN (
        'application_created',
        'applications_moved',
        'stages_changed',
        'panel_changed',
        'scorecards_changed',
        'candidates_changed'
    )),
    stage_ids uuid[] NOT NULL DEFAULT '{}' CHECK (cardinality(stage_ids) BETWEEN 0 AND 22),
    application_ids uuid[] NOT NULL DEFAULT '{}' CHECK (cardinality(application_ids) BETWEEN 0 AND 100),
    created_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (organization_id, business_unit_id, job_id)
        REFERENCES jobs (organization_id, business_unit_id, id)
);

-- The poll reads (tx_id, id) after its position and below the horizon.
CREATE INDEX pipeline_events_poll_idx ON pipeline_events (tx_id, id);
-- Catch-up and replay read one job's rows in the same order.
CREATE INDEX pipeline_events_catch_up_idx ON pipeline_events (job_id, tx_id, id);

ALTER TABLE pipeline_events ENABLE ROW LEVEL SECURITY;
ALTER TABLE pipeline_events FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON pipeline_events
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));

-- No tenant data: read and written in system scope only (ADR 0009 §2).
-- The horizon samples decide how far the frontier may advance; a worker outage
-- of any length therefore never moves it.
CREATE TABLE pipeline_event_horizons (
    sampled_at timestamptz PRIMARY KEY,
    horizon bigint NOT NULL
);

-- The one value that says where the sweeper has deleted. Monotonic, committed
-- before the delete it announces, and compared by poll and replay only.
CREATE TABLE pipeline_event_frontier (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    frontier bigint NOT NULL
);
INSERT INTO pipeline_event_frontier (frontier) VALUES (0);
