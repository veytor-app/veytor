-- Automatic talent rediscovery (talent pool search spec §§5.5, 5.6 and 6.6; ADR 0012 section 6).

CREATE TABLE talent_rediscovery_runs (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    trigger text NOT NULL CHECK (trigger IN ('job_opened', 'job_reopened')),
    opened_at timestamptz NOT NULL,
    criteria_digest bytea NOT NULL CHECK (octet_length(criteria_digest) = 32),
    query_digest bytea NOT NULL CHECK (octet_length(query_digest) = 32),
    status text NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'succeeded', 'skipped', 'failed')),
    semantic text CHECK (semantic IN ('used', 'unavailable')),
    filter jsonb,
    failure_code text CHECK (failure_code IN ('job_not_open', 'job_changed', 'provider_error')),
    created_at timestamptz NOT NULL,
    completed_at timestamptz,
    budget_reserved_at timestamptz,
    UNIQUE (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id)
        REFERENCES jobs (organization_id, business_unit_id, id)
);

CREATE UNIQUE INDEX talent_rediscovery_runs_one_pending
    ON talent_rediscovery_runs (organization_id, job_id) WHERE status = 'pending';
CREATE INDEX talent_rediscovery_runs_latest
    ON talent_rediscovery_runs (organization_id, business_unit_id, job_id, created_at DESC, id DESC);

CREATE TABLE rediscovery_suggestions (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    run_id uuid NOT NULL,
    source_channel text NOT NULL DEFAULT 'talent_rediscovery'
        CHECK (source_channel = 'talent_rediscovery'),
    rank integer NOT NULL CHECK (rank BETWEEN 1 AND 20),
    status text NOT NULL DEFAULT 'suggested'
        CHECK (status IN ('suggested', 'added', 'dismissed', 'superseded')),
    justification jsonb NOT NULL,
    ai_scoring_grant_id uuid NOT NULL,
    talent_pool_grant_id uuid NOT NULL,
    ai_audit_entry_id uuid NOT NULL,
    application_id uuid,
    decided_by uuid,
    decided_at timestamptz,
    created_at timestamptz NOT NULL,
    FOREIGN KEY (organization_id, business_unit_id, job_id)
        REFERENCES jobs (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id, run_id)
        REFERENCES talent_rediscovery_runs (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id, application_id)
        REFERENCES applications (organization_id, business_unit_id, job_id, id)
);

CREATE UNIQUE INDEX rediscovery_suggestions_one_live
    ON rediscovery_suggestions (organization_id, job_id, candidate_id)
    WHERE status IN ('suggested', 'added');
CREATE INDEX rediscovery_suggestions_by_candidate
    ON rediscovery_suggestions (organization_id, business_unit_id, candidate_id);
CREATE INDEX rediscovery_suggestions_by_job
    ON rediscovery_suggestions (organization_id, business_unit_id, job_id, status);

-- One claim per organization, so at most one run of an organization is live (ADR 0012 section 6).
CREATE TABLE talent_rediscovery_leases (
    organization_id uuid PRIMARY KEY REFERENCES organizations (id),
    run_id uuid NOT NULL,
    owner uuid NOT NULL,
    expires_at timestamptz NOT NULL
);

DO $$
DECLARE
    table_name text;
BEGIN
    FOREACH table_name IN ARRAY ARRAY[
        'talent_rediscovery_runs', 'rediscovery_suggestions', 'talent_rediscovery_leases']
    LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', table_name);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', table_name);
        EXECUTE format(
            'CREATE POLICY tenant_isolation ON %I
                 USING (organization_id = (SELECT talvoro_current_organization())
                        OR (SELECT talvoro_system_access()))
                 WITH CHECK (organization_id = (SELECT talvoro_current_organization())
                        OR (SELECT talvoro_system_access()))', table_name);
    END LOOP;
END
$$;

-- A rediscovery suggestion's audit row is computed from stored data, with no provider call of its
-- own, as a search's is.
ALTER TABLE ai_scoring_audit_logs DROP CONSTRAINT ai_scoring_audit_logs_usage_record_check;
ALTER TABLE ai_scoring_audit_logs
    ADD CONSTRAINT ai_scoring_audit_logs_usage_record_check
    CHECK (usage_record_id IS NOT NULL
           OR (chain_version = 2
               AND feature IN ('fit.score', 'talent.search', 'talent.rediscovery')));
