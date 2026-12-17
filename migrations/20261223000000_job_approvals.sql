-- Job approvals (docs/specs/job-requisitions.md §5.4; ADR 0005 §1).
--
-- One row per submission of a job, so the history of who asked and who decided survives later
-- edits. A job has at most one row without a decision, and it has one exactly while the job is
-- `pending_approval` (kept by the job workflow module, not by a trigger: ADR 0005 §1).
--
-- The CHECK constraints are backstops of the workflow module: the deciding principal of an
-- approval or a rejection is a user, never an API key; a decision, its time, and its principal
-- are all set or all null; and only an approval can be a self-approval.

CREATE TABLE job_approvals (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    -- The submitting principal: { kind: "user" | "api_key", id }.
    submitted_by jsonb NOT NULL
        CHECK (jsonb_typeof(submitted_by) = 'object'
               AND (submitted_by ->> 'kind' IN ('user', 'api_key')) IS TRUE
               AND (submitted_by ->> 'id') IS NOT NULL),
    submitted_at timestamptz NOT NULL,
    -- The non-cancelled openings at submission.
    headcount integer NOT NULL CHECK (headcount BETWEEN 1 AND 100),
    -- The pay that is being approved, as in `jobs`.
    salary_min_cents bigint,
    salary_max_cents bigint,
    currency text NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    salary_period text CHECK (salary_period IN ('year', 'month', 'week', 'day', 'hour')),
    -- The guardrail rule set version at submission.
    rules_version text NOT NULL CHECK (char_length(rules_version) BETWEEN 1 AND 64),
    -- The `warn` findings the approver saw.
    warning_rule_ids text[] NOT NULL DEFAULT '{}',
    decision text CHECK (decision IN ('approved', 'rejected', 'withdrawn')),
    -- The deciding principal, as `submitted_by`. A withdrawal may name an API key.
    decided_by jsonb
        CHECK (decided_by IS NULL
               OR (jsonb_typeof(decided_by) = 'object'
                   AND (decided_by ->> 'kind' IN ('user', 'api_key')) IS TRUE
                   AND (decided_by ->> 'id') IS NOT NULL)),
    decided_at timestamptz,
    -- The approver's reason, 1 to 1,000 characters: staff free text.
    comment text CHECK (comment IS NULL OR char_length(comment) BETWEEN 1 AND 1000),
    -- An owner approved their own submission (the separation of duties exception, Q1).
    self_approved boolean NOT NULL DEFAULT false,
    CHECK ((decision IS NULL) = (decided_at IS NULL)),
    CHECK ((decision IS NULL) = (decided_by IS NULL)),
    CHECK (decision IS NULL OR decision = 'withdrawn' OR decided_by ->> 'kind' = 'user'),
    CHECK (NOT self_approved OR decision IS NOT DISTINCT FROM 'approved'),
    CHECK (decision IS DISTINCT FROM 'rejected' OR comment IS NOT NULL),
    CHECK ((salary_min_cents IS NULL) = (salary_max_cents IS NULL)),
    CHECK ((salary_min_cents IS NULL) = (salary_period IS NULL)),
    FOREIGN KEY (organization_id, business_unit_id) REFERENCES business_units (organization_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id)
        REFERENCES jobs (organization_id, business_unit_id, id)
);

-- At most one pending approval per job.
CREATE UNIQUE INDEX job_approvals_one_pending
    ON job_approvals (job_id) WHERE decision IS NULL;

-- A job's approvals, newest first.
CREATE INDEX job_approvals_job_idx
    ON job_approvals (organization_id, business_unit_id, job_id, submitted_at DESC, id DESC);

ALTER TABLE job_approvals ENABLE ROW LEVEL SECURITY;
ALTER TABLE job_approvals FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON job_approvals
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));
