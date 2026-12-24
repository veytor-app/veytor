-- Referral link storage (career-site-and-fast-apply §§5.6–5.8, 7.10).
-- Storage only: the operations and the attribution that write these rows come later.
-- Every foreign key names the organization, and the unit where the table is unit-owned.

CREATE TABLE referral_links (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    referrer_user_id uuid NOT NULL,
    code text NOT NULL UNIQUE CHECK (code ~ '^[0-9A-Za-z]{22}$'),
    created_at timestamptz NOT NULL,
    -- One link per job and referrer.
    UNIQUE (organization_id, job_id, referrer_user_id),
    -- The target of the foreign keys that bind an application or a submission to a link of its
    -- own job.
    UNIQUE (organization_id, business_unit_id, job_id, id),
    FOREIGN KEY (organization_id, business_unit_id, job_id)
        REFERENCES jobs (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, referrer_user_id)
        REFERENCES users (organization_id, id)
);

-- The caller's own links in one unit, newest first.
CREATE INDEX referral_links_referrer_idx
    ON referral_links
        (organization_id, business_unit_id, referrer_user_id, created_at DESC, id DESC);

ALTER TABLE applications
    ADD COLUMN referral_link_id uuid,
    ADD CONSTRAINT applications_referral_link_of_referral
        CHECK ((referral_link_id IS NOT NULL) = (source = 'referral')),
    ADD CONSTRAINT applications_referral_link_fk
        FOREIGN KEY (organization_id, business_unit_id, job_id, referral_link_id)
        REFERENCES referral_links (organization_id, business_unit_id, job_id, id);

ALTER TABLE application_submissions
    ADD COLUMN referral_link_id uuid,
    ADD CONSTRAINT application_submissions_referral_link_of_referral
        CHECK ((referral_link_id IS NOT NULL) = (source = 'referral')),
    ADD CONSTRAINT application_submissions_referral_link_fk
        FOREIGN KEY (organization_id, business_unit_id, job_id, referral_link_id)
        REFERENCES referral_links (organization_id, business_unit_id, job_id, id);

-- The count of the applications of each link.
CREATE INDEX applications_referral_link_idx
    ON applications (organization_id, business_unit_id, referral_link_id)
    WHERE referral_link_id IS NOT NULL;

ALTER TABLE referral_links ENABLE ROW LEVEL SECURITY;
ALTER TABLE referral_links FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON referral_links
    USING (organization_id = (SELECT talvoro_current_organization())
           OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization())
           OR (SELECT talvoro_system_access()));
