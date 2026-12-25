-- Offers and their approvals (offers and onboarding spec §5.1, §5.2; ADR 0015 A1).

-- The revision a staff move names, so a move prepared before another change is stale (§7.15).
ALTER TABLE applications ADD COLUMN revision bigint NOT NULL DEFAULT 0 CHECK (revision >= 0);

-- The target of the offers' composite foreign key to the opening they reserve.
ALTER TABLE job_openings
    ADD CONSTRAINT job_openings_scope_key UNIQUE (organization_id, business_unit_id, job_id, id);

CREATE TABLE job_offers (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    application_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    job_opening_id uuid NOT NULL,
    status text NOT NULL DEFAULT 'draft' CHECK (status IN
        ('draft', 'pending_approver', 'approved', 'sent_to_candidate',
         'accepted', 'declined', 'withdrawn')),
    revision integer NOT NULL DEFAULT 1 CHECK (revision >= 1),
    contract_type text NOT NULL,
    start_date date,
    currency text CHECK (currency ~ '^[A-Z]{3}$'),
    base_salary_cents bigint,
    salary_period text,
    sign_on_bonus_cents bigint CHECK (sign_on_bonus_cents BETWEEN 1 AND 100000000000),
    variable_pay_target_cents bigint
        CHECK (variable_pay_target_cents BETWEEN 1 AND 100000000000),
    additional_terms text CHECK (char_length(additional_terms) <= 5000),
    letter_body text CHECK (char_length(letter_body) <= 20000),
    rendered_letter text,
    terms_snapshot jsonb CHECK (jsonb_typeof(terms_snapshot) = 'object'),
    letter_sha256 bytea CHECK (octet_length(letter_sha256) = 32),
    approver_user_ids uuid[] NOT NULL DEFAULT '{}' CHECK (cardinality(approver_user_ids) <= 3),
    submitted_by jsonb CHECK (jsonb_typeof(submitted_by) = 'object'),
    submitted_at timestamptz,
    approved_at timestamptz,
    submitted_recipient_sha256 text,
    approved_recipient_sha256 text,
    recipient_authorized_by uuid,
    recipient_authorized_sha256 text,
    expires_in_days smallint NOT NULL DEFAULT 7 CHECK (expires_in_days BETWEEN 1 AND 30),
    sent_at timestamptz,
    expires_at timestamptz,
    link_version integer NOT NULL DEFAULT 0 CHECK (link_version >= 0),
    link_delivery text CHECK (link_delivery IN ('email', 'no_email', 'phone', 'shared')),
    share_grant_id uuid,
    answered_at timestamptz,
    signature_name text CHECK (char_length(signature_name) BETWEEN 2 AND 200),
    signed_letter_sha256 bytea CHECK (octet_length(signed_letter_sha256) = 32),
    signed_disclosure_sha256 bytea CHECK (octet_length(signed_disclosure_sha256) = 32),
    signature_ip inet,
    signature_user_agent text CHECK (char_length(signature_user_agent) <= 500),
    decline_reason text CHECK (decline_reason IN
        ('compensation', 'accepted_other_offer', 'role_or_scope', 'location_or_remote',
         'start_date', 'personal', 'other')),
    decline_note text CHECK (char_length(decline_note) <= 1000),
    signed_disclosure_version integer,
    signed_disclosure_locale text CHECK (signed_disclosure_locale IN ('en-US', 'pt-BR')),
    signed_disclosure_pack text CHECK (signed_disclosure_pack IN ('us', 'eu', 'br', 'generic')),
    recipient_email_sha256 text,
    provenance_email_sha256 text,
    answered_email_sha256 text,
    answer_proof text CHECK (answer_proof IN ('email_link', 'phone_code', 'staff_statement')),
    withdrawn_at timestamptz,
    withdrawn_reason text CHECK (withdrawn_reason IN ('staff', 'candidate_erased')),
    erased_at timestamptz,
    created_by jsonb NOT NULL CHECK (jsonb_typeof(created_by) = 'object'),
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    UNIQUE (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id, application_id)
        REFERENCES applications (organization_id, business_unit_id, job_id, id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id, job_opening_id)
        REFERENCES job_openings (organization_id, business_unit_id, job_id, id),

    -- The database half of the dispatch lock. A rule on a column that erasure keeps holds
    -- always; a rule on a column that erasure clears holds only while `erased_at` is null.
    -- `IS TRUE`/`IS NOT NULL` everywhere: a CHECK that evaluates to NULL passes.
    CONSTRAINT job_offers_dispatch_marker CHECK (
        status NOT IN ('sent_to_candidate', 'accepted', 'declined')
        OR (approved_at IS NOT NULL AND sent_at IS NOT NULL AND expires_at IS NOT NULL
            AND link_version >= 1)),
    CONSTRAINT job_offers_dispatch_snapshot CHECK (
        status NOT IN ('sent_to_candidate', 'accepted', 'declined') OR erased_at IS NOT NULL
        OR (rendered_letter IS NOT NULL AND terms_snapshot IS NOT NULL
            AND letter_sha256 IS NOT NULL AND provenance_email_sha256 IS NOT NULL)),
    CONSTRAINT job_offers_approved CHECK (status <> 'approved' OR approved_at IS NOT NULL),
    CONSTRAINT job_offers_draft CHECK (
        status <> 'draft'
        OR (approved_at IS NULL AND rendered_letter IS NULL AND terms_snapshot IS NULL
            AND submitted_recipient_sha256 IS NULL)),
    CONSTRAINT job_offers_recipient CHECK (
        status NOT IN ('pending_approver', 'approved') OR erased_at IS NOT NULL
        OR (submitted_recipient_sha256 IS NOT NULL
            AND (status <> 'approved' OR approved_recipient_sha256 IS NOT NULL))),
    CONSTRAINT job_offers_answered CHECK (
        status NOT IN ('accepted', 'declined') OR erased_at IS NOT NULL
        OR (answered_email_sha256 IS NOT NULL AND answer_proof IS NOT NULL)),
    CONSTRAINT job_offers_answer_proof CHECK (
        status NOT IN ('accepted', 'declined') OR answer_proof IS NOT NULL),
    CONSTRAINT job_offers_accepted CHECK (
        status <> 'accepted'
        OR (signed_disclosure_sha256 IS NOT NULL AND signed_disclosure_pack IS NOT NULL
            AND signed_disclosure_version IS NOT NULL AND answered_at IS NOT NULL
            AND (erased_at IS NOT NULL
                 OR (signed_letter_sha256 IS NOT NULL AND signature_name IS NOT NULL
                     AND signed_disclosure_locale IS NOT NULL
                     AND (signed_letter_sha256 = letter_sha256) IS TRUE)))),
    -- Pay after erasure (§7.13): required while not erased, and kept by an accepted offer.
    CONSTRAINT job_offers_base_salary CHECK (
        erased_at IS NOT NULL OR status = 'draft'
        OR (status = 'withdrawn' AND sent_at IS NULL)
        OR (base_salary_cents IS NOT NULL AND start_date IS NOT NULL
            AND currency IS NOT NULL AND salary_period IS NOT NULL)),
    CONSTRAINT job_offers_base_salary_range CHECK (
        base_salary_cents BETWEEN 1 AND 100000000000),
    CONSTRAINT job_offers_salary_period CHECK (
        salary_period IN ('year', 'month', 'week', 'day', 'hour')),
    CONSTRAINT job_offers_accepted_pay CHECK (
        status <> 'accepted'
        OR (base_salary_cents IS NOT NULL AND currency IS NOT NULL
            AND salary_period IS NOT NULL AND start_date IS NOT NULL)),
    CONSTRAINT job_offers_withdrawn CHECK (
        (withdrawn_at IS NULL) = (withdrawn_reason IS NULL)
        AND (status = 'withdrawn') = (withdrawn_at IS NOT NULL)),
    CONSTRAINT job_offers_withdrawn_after_send CHECK (
        status <> 'withdrawn' OR sent_at IS NULL
        OR (approved_at IS NOT NULL
            AND (erased_at IS NOT NULL
                 OR (rendered_letter IS NOT NULL AND terms_snapshot IS NOT NULL
                     AND letter_sha256 IS NOT NULL AND provenance_email_sha256 IS NOT NULL))))
);

-- One live offer per application, and one per opening.
CREATE UNIQUE INDEX job_offers_application_live_idx
    ON job_offers (application_id) WHERE status NOT IN ('declined', 'withdrawn');
CREATE UNIQUE INDEX job_offers_opening_live_idx
    ON job_offers (job_opening_id)
    WHERE status IN ('pending_approver', 'approved', 'sent_to_candidate');
CREATE INDEX job_offers_list_idx
    ON job_offers (organization_id, business_unit_id, updated_at DESC, id DESC);
CREATE INDEX job_offers_application_idx
    ON job_offers (organization_id, business_unit_id, application_id, created_at DESC, id DESC);
CREATE INDEX job_offers_candidate_idx
    ON job_offers (organization_id, business_unit_id, candidate_id);
CREATE INDEX job_offers_job_live_idx
    ON job_offers (organization_id, business_unit_id, job_id)
    WHERE status IN ('pending_approver', 'approved', 'sent_to_candidate');

CREATE TABLE offer_approvals (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    offer_id uuid NOT NULL,
    revision integer NOT NULL CHECK (revision >= 1),
    approver_user_id uuid NOT NULL,
    letter_sha256 bytea CHECK (octet_length(letter_sha256) = 32),
    erased_at timestamptz,
    decision text CHECK (decision IN ('approved', 'rejected', 'superseded')),
    decided_at timestamptz,
    comment text CHECK (char_length(comment) BETWEEN 1 AND 1000),
    self_approved boolean NOT NULL DEFAULT false,
    CHECK (erased_at IS NOT NULL OR letter_sha256 IS NOT NULL),
    CHECK ((decision IS NULL) = (decided_at IS NULL)),
    UNIQUE (offer_id, revision, approver_user_id),
    FOREIGN KEY (organization_id, business_unit_id, offer_id)
        REFERENCES job_offers (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, approver_user_id) REFERENCES users (organization_id, id)
);

CREATE INDEX offer_approvals_pending_idx
    ON offer_approvals (organization_id, approver_user_id, offer_id) WHERE decision IS NULL;

ALTER TABLE job_offers ENABLE ROW LEVEL SECURITY;
ALTER TABLE job_offers FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON job_offers
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));

ALTER TABLE offer_approvals ENABLE ROW LEVEL SECURITY;
ALTER TABLE offer_approvals FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON offer_approvals
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));
