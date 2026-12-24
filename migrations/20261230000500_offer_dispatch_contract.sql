-- Dispatch and signature storage of offers (offers spec §5.3, §5.7, §7.6 to §7.8, §7.16; ADR 0015
-- A2, A3, A7). Storage only: the jobs and routes that write these rows come later. The other
-- dispatch and answer columns of job_offers came with the offers table.

-- The target of the foreign keys that bind a row to an offer of one candidate.
ALTER TABLE job_offers
    ADD CONSTRAINT job_offers_candidate_key
        UNIQUE (organization_id, business_unit_id, candidate_id, id),
    -- What happened to the last code request of a phone-bound offer (ADR 0015 A7). Staff read it;
    -- no public response says it.
    ADD COLUMN code_request_outcome text CHECK (code_request_outcome IN
        ('sent', 'throttled', 'capped', 'channel_unavailable', 'ineligible')),
    ADD COLUMN code_requested_at timestamptz,
    ADD CONSTRAINT job_offers_code_request
        CHECK ((code_request_outcome IS NULL) = (code_requested_at IS NULL));

-- One row per staff share. `checklist_id` has no foreign key until the checklists exist.
CREATE TABLE link_share_grants (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    offer_id uuid,
    checklist_id uuid,
    link_version integer NOT NULL CHECK (link_version >= 1),
    -- The candidate's contact binding at the share; null once erased.
    binding_sha256 text,
    carries_from_grant_id uuid,
    shared_by uuid NOT NULL,
    created_at timestamptz NOT NULL,
    CHECK ((offer_id IS NULL) <> (checklist_id IS NULL)),
    CHECK (carries_from_grant_id IS NULL OR checklist_id IS NOT NULL),
    CHECK (carries_from_grant_id <> id),
    UNIQUE (organization_id, business_unit_id, candidate_id, offer_id, id),
    UNIQUE (organization_id, business_unit_id, candidate_id, checklist_id, id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id)
        REFERENCES candidates (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id, offer_id)
        REFERENCES job_offers (organization_id, business_unit_id, candidate_id, id),
    -- A grant carries only from a grant of the same checklist.
    FOREIGN KEY (organization_id, business_unit_id, candidate_id, checklist_id,
                 carries_from_grant_id)
        REFERENCES link_share_grants
            (organization_id, business_unit_id, candidate_id, checklist_id, id),
    FOREIGN KEY (organization_id, shared_by) REFERENCES users (organization_id, id)
);

CREATE INDEX link_share_grants_candidate_idx
    ON link_share_grants (organization_id, business_unit_id, candidate_id);

-- The share of the current link version, which is a grant of this offer.
ALTER TABLE job_offers
    ADD CONSTRAINT job_offers_share_grant
        FOREIGN KEY (organization_id, business_unit_id, candidate_id, id, share_grant_id)
        REFERENCES link_share_grants
            (organization_id, business_unit_id, candidate_id, offer_id, id);

-- The outbox of the offers' emails (ADR 0008 §2). `checklist_id` and `document_id` have no
-- foreign key until onboarding exists. No address and no link is ever stored here.
CREATE TABLE offer_emails (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    offer_id uuid NOT NULL,
    checklist_id uuid,
    document_id uuid,
    kind text NOT NULL CHECK (kind IN
        ('approval_request', 'offer_sent', 'offer_accepted_receipt', 'offer_answered',
         'onboarding_invitation', 'onboarding_reupload_requested', 'onboarding_completed',
         'onboarding_document_alert')),
    recipient jsonb NOT NULL,
    link_version integer CHECK (link_version >= 1),
    recipient_email_sha256 text,
    status text NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'sending', 'sent', 'skipped', 'failed')),
    claimed_until timestamptz,
    claim_token uuid,
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts BETWEEN 0 AND 5),
    message_id text,
    skip_reason text CHECK (skip_reason IN
        ('no_email', 'candidate_erased', 'link_superseded', 'offer_withdrawn',
         'recipient_inactive', 'recipient_changed', 'shared_record', 'recipient_no_access')),
    created_at timestamptz NOT NULL,
    completed_at timestamptz,
    -- `IS TRUE`: a CHECK that evaluates to NULL passes.
    CONSTRAINT offer_emails_recipient CHECK (
        CASE WHEN kind IN ('approval_request', 'offer_answered')
            THEN (recipient ->> 'kind' = 'user' AND recipient ->> 'id' IS NOT NULL
                  AND recipient - 'kind' - 'id' = '{}'
                  AND recipient_email_sha256 IS NULL) IS TRUE
            ELSE recipient = '{"kind": "candidate"}'
        END),
    CHECK ((status = 'sending') = (claimed_until IS NOT NULL)),
    CHECK ((status = 'sending') = (claim_token IS NOT NULL)),
    CHECK ((status IN ('sent', 'skipped', 'failed')) = (completed_at IS NOT NULL)),
    CHECK ((status = 'skipped') = (skip_reason IS NOT NULL)),
    FOREIGN KEY (organization_id, business_unit_id, offer_id)
        REFERENCES job_offers (organization_id, business_unit_id, id)
);

CREATE INDEX offer_emails_offer_idx
    ON offer_emails (organization_id, business_unit_id, offer_id, created_at);
CREATE INDEX offer_emails_recovery_idx
    ON offer_emails (organization_id, created_at) WHERE status IN ('pending', 'sending');

DO $$
DECLARE
    table_name text;
BEGIN
    FOREACH table_name IN ARRAY ARRAY['offer_emails', 'link_share_grants']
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

-- The code of a phone-bound offer (ADR 0015 A7): a challenge of its own purpose, which names the
-- candidate, the offer and the link version. A recovery challenge still names no offer.
ALTER TABLE identity_challenges
    DROP CONSTRAINT identity_challenges_purpose_check,
    -- (purpose = 'recovery') = (candidate_id IS NOT NULL)
    DROP CONSTRAINT identity_challenges_check2,
    ADD COLUMN offer_id uuid,
    ADD COLUMN link_version integer CHECK (link_version >= 1),
    ADD CONSTRAINT identity_challenges_purpose_check CHECK
        (purpose IN ('portal_sign_in', 'submission_confirm', 'recovery', 'offer_proof')),
    ADD CONSTRAINT identity_challenges_candidate_purpose
        CHECK ((purpose IN ('recovery', 'offer_proof')) = (candidate_id IS NOT NULL)),
    ADD CONSTRAINT identity_challenges_offer_purpose
        CHECK ((purpose = 'offer_proof') = (offer_id IS NOT NULL)),
    ADD CONSTRAINT identity_challenges_offer_version
        CHECK ((offer_id IS NULL) = (link_version IS NULL)),
    ADD CONSTRAINT identity_challenges_offer
        FOREIGN KEY (organization_id, business_unit_id, candidate_id, offer_id)
        REFERENCES job_offers (organization_id, business_unit_id, candidate_id, id)
        ON DELETE CASCADE;

-- The per-version cap of code requests and the newest live challenge of a version.
CREATE INDEX identity_challenges_offer_idx
    ON identity_challenges (organization_id, offer_id, link_version, created_at)
    WHERE offer_id IS NOT NULL;

-- A stage email that an acceptance through a shared link caused is not sent (offers spec §7.8).
ALTER TABLE stage_automation_runs
    -- The outcome codes by status.
    DROP CONSTRAINT stage_automation_runs_check4,
    ADD CONSTRAINT stage_automation_runs_outcome CHECK (CASE status
        WHEN 'skipped' THEN (outcome_code IN
            ('stage_left', 'candidate_erased', 'no_email', 'no_recipient', 'shared_record')) IS TRUE
        WHEN 'failed' THEN (outcome_code = 'send_failed') IS TRUE
        ELSE outcome_code IS NULL END);
