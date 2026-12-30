-- Invitations and results share the application and template scope (§5.2).
-- A run can issue only for its own stage entry, even across RLS boundaries.
ALTER TABLE stage_automation_runs ADD CONSTRAINT stage_automation_runs_invitation_key
    UNIQUE (organization_id, business_unit_id, application_id, transition_id, id);

CREATE TABLE assessment_submissions (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    application_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    template_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('questionnaire', 'technical', 'disc')),
    template_snapshot jsonb NOT NULL CHECK (jsonb_typeof(template_snapshot) = 'object'),
    time_limit_minutes smallint CHECK (time_limit_minutes BETWEEN 1 AND 480),
    passing_score smallint CHECK (passing_score BETWEEN 0 AND 100),
    advance_to_stage_id uuid,
    invited_stage_id uuid NOT NULL,
    invited_transition_id uuid NOT NULL,
    status text NOT NULL DEFAULT 'invited'
        CHECK (status IN ('invited', 'started', 'submitted', 'timed_out', 'expired', 'cancelled')),
    link_version integer NOT NULL DEFAULT 1 CHECK (link_version > 0),
    signing_generation bigint NOT NULL DEFAULT 1 CHECK (signing_generation = 1),
    recipient_email_sha256 text CHECK (recipient_email_sha256 ~ '^[0-9a-f]{64}$'),
    expires_at timestamptz NOT NULL,
    notice_version integer CHECK (notice_version > 0),
    notice_sha256 text CHECK (notice_sha256 ~ '^[0-9a-f]{64}$'),
    started_at timestamptz,
    deadline_at timestamptz,
    answers jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(answers) = 'object'),
    answers_saved_at timestamptz,
    finalized_at timestamptz,
    cancel_reason text CHECK (cancel_reason IN (
        'staff', 'candidate_erased', 'recipient_changed', 'staff_voided'
    )),
    voided_at timestamptz,
    voided_by jsonb,
    void_reason text CHECK (void_reason IN ('wrong_recipient', 'sent_in_error', 'other')),
    earned_points integer,
    total_points integer,
    knockout_flagged boolean,
    passed boolean,
    disc_d smallint CHECK (disc_d BETWEEN 0 AND 10000),
    disc_i smallint CHECK (disc_i BETWEEN 0 AND 10000),
    disc_s smallint CHECK (disc_s BETWEEN 0 AND 10000),
    disc_c smallint CHECK (disc_c BETWEEN 0 AND 10000),
    progression text CHECK (progression IN (
        'advanced', 'incomplete', 'not_passed', 'knockout', 'stage_left',
        'target_unavailable', 'job_not_open', 'held', 'erased'
    )),
    progression_transition_id uuid,
    automation_run_id uuid UNIQUE,
    results_erased_at timestamptz,
    invitation_email text NOT NULL CHECK (invitation_email IN (
        'pending', 'sending', 'sent', 'failed', 'recipient_changed', 'no_email', 'shared'
    )),
    claimed_until timestamptz,
    claim_token uuid,
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts BETWEEN 0 AND 5),
    frozen_delivery jsonb,
    shared_at timestamptz,
    invited_by jsonb NOT NULL,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,

    FOREIGN KEY (organization_id, business_unit_id, application_id, invited_transition_id, automation_run_id)
        REFERENCES stage_automation_runs (organization_id, business_unit_id, application_id, transition_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id, application_id)
        REFERENCES applications (organization_id, business_unit_id, job_id, id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id, application_id)
        REFERENCES applications (organization_id, business_unit_id, candidate_id, id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id, template_id)
        REFERENCES assessment_templates (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id, invited_stage_id)
        REFERENCES pipeline_stages (organization_id, business_unit_id, job_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id, advance_to_stage_id)
        REFERENCES pipeline_stages (organization_id, business_unit_id, job_id, id),
    FOREIGN KEY (organization_id, business_unit_id, application_id, invited_transition_id)
        REFERENCES stage_transitions (organization_id, business_unit_id, application_id, id),
    FOREIGN KEY (organization_id, business_unit_id, application_id, progression_transition_id)
        REFERENCES stage_transitions (organization_id, business_unit_id, application_id, id),

    CHECK (kind <> 'technical' OR time_limit_minutes IS NOT NULL),
    CHECK (kind <> 'disc' OR passing_score IS NULL),
    CHECK ((passing_score IS NOT NULL) = (advance_to_stage_id IS NOT NULL)),
    CHECK ((started_at IS NOT NULL) = (deadline_at IS NOT NULL)),
    CHECK ((started_at IS NOT NULL) = (notice_version IS NOT NULL)),
    CHECK ((started_at IS NOT NULL) = (notice_sha256 IS NOT NULL)),
    CHECK (status = 'cancelled' OR
        (started_at IS NOT NULL) = (status IN ('started', 'submitted', 'timed_out'))),
    CHECK ((finalized_at IS NOT NULL) = (status IN ('submitted', 'timed_out', 'expired', 'cancelled'))),
    CHECK ((cancel_reason IS NOT NULL) = (status = 'cancelled')),
    CHECK ((voided_at IS NOT NULL) = (cancel_reason IS NOT DISTINCT FROM 'staff_voided')),
    CHECK ((voided_by IS NOT NULL) = (voided_at IS NOT NULL)),
    CHECK ((void_reason IS NOT NULL) = (voided_at IS NOT NULL)),
    CHECK (voided_at IS NULL OR started_at IS NOT NULL),
    CHECK ((invitation_email = 'sending') = (claimed_until IS NOT NULL)),
    CHECK ((invitation_email = 'sending') = (claim_token IS NOT NULL)),
    CHECK (invitation_email <> 'shared' OR shared_at IS NOT NULL),
    CHECK ((recipient_email_sha256 IS NULL) =
        (results_erased_at IS NOT NULL OR invitation_email IN ('shared', 'no_email'))),

    -- Voids retain the original result. Erasure removes it, including on a void.
    CHECK (results_erased_at IS NULL OR (
        finalized_at IS NOT NULL AND answers = '{}' AND answers_saved_at IS NULL
        AND frozen_delivery IS NULL AND (progression IS NULL OR progression = 'erased')
    )),
    CHECK (progression IS DISTINCT FROM 'erased' OR results_erased_at IS NOT NULL),
    CHECK (results_erased_at IS NOT NULL OR
        (progression_transition_id IS NOT NULL) = (progression IS NOT DISTINCT FROM 'advanced')),
    CHECK (results_erased_at IS NOT NULL OR
        (progression IS NOT NULL) = (passing_score IS NOT NULL AND
            (status IN ('submitted', 'timed_out') OR voided_at IS NOT NULL))),
    CHECK ((earned_points IS NOT NULL) = (results_erased_at IS NULL AND kind <> 'disc'
        AND (status IN ('submitted', 'timed_out') OR voided_at IS NOT NULL))),
    CHECK ((total_points IS NOT NULL) = (earned_points IS NOT NULL)),
    CHECK ((knockout_flagged IS NOT NULL) = (earned_points IS NOT NULL)),
    CHECK (earned_points BETWEEN 0 AND total_points),
    CHECK ((passed IS NOT NULL) = (earned_points IS NOT NULL AND passing_score IS NOT NULL
        AND progression IS DISTINCT FROM 'incomplete')),
    CHECK (passed IS NULL OR passed =
        (earned_points::bigint * 100 >= passing_score::bigint * total_points)),
    CHECK (num_nonnulls(disc_d, disc_i, disc_s, disc_c) IN (0, 4)),
    CHECK (disc_d IS NULL OR (kind = 'disc' AND results_erased_at IS NULL
        AND (status IN ('submitted', 'timed_out') OR voided_at IS NOT NULL)
        AND disc_d + disc_i + disc_s + disc_c = 10000)),
    -- A completed DISC attempt has a vector only when all 24 blocks were answered.
    CHECK (kind <> 'disc' OR results_erased_at IS NOT NULL
        OR (status NOT IN ('submitted', 'timed_out') AND voided_at IS NULL)
        OR (disc_d IS NOT NULL) = (jsonb_array_length(jsonb_path_query_array(answers, '$.*')) = 24))
);

CREATE UNIQUE INDEX assessment_submissions_live_idx
    ON assessment_submissions (application_id, template_id)
    WHERE status NOT IN ('expired', 'cancelled');

CREATE INDEX assessment_submissions_candidate_idx
    ON assessment_submissions (organization_id, business_unit_id, candidate_id);

ALTER TABLE assessment_submissions ENABLE ROW LEVEL SECURITY;
ALTER TABLE assessment_submissions FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON assessment_submissions
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));
