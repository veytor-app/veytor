-- Suspected spam clusters (analytics and spam spec §5.1 to §5.5, ADR 0021 A3, A5, A6).
--
-- A fingerprint is 64 bits derived from a resume's text, and a network bucket is a keyed digest of
-- a network prefix for one day. No table holds resume text, an address, or a prefix.

CREATE TABLE resume_fingerprints (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid NOT NULL,
    application_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    document_id uuid NOT NULL,
    simhash bigint NOT NULL,
    band_0 integer NOT NULL CHECK (band_0 = (simhash & 65535)),
    band_1 integer NOT NULL CHECK (band_1 = ((simhash >> 16) & 65535)),
    band_2 integer NOT NULL CHECK (band_2 = ((simhash >> 32) & 65535)),
    band_3 integer NOT NULL CHECK (band_3 = ((simhash >> 48) & 65535)),
    detector_version smallint NOT NULL CHECK (detector_version >= 1),
    created_at timestamptz NOT NULL,
    UNIQUE (organization_id, application_id, document_id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id, application_id)
        REFERENCES applications (organization_id, business_unit_id, candidate_id, id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id, document_id)
        REFERENCES candidate_documents (organization_id, business_unit_id, candidate_id, id)
        ON DELETE CASCADE
);

CREATE INDEX resume_fingerprints_band_0_idx
    ON resume_fingerprints (organization_id, business_unit_id, band_0, created_at);
CREATE INDEX resume_fingerprints_band_1_idx
    ON resume_fingerprints (organization_id, business_unit_id, band_1, created_at);
CREATE INDEX resume_fingerprints_band_2_idx
    ON resume_fingerprints (organization_id, business_unit_id, band_2, created_at);
CREATE INDEX resume_fingerprints_band_3_idx
    ON resume_fingerprints (organization_id, business_unit_id, band_3, created_at);
CREATE INDEX resume_fingerprints_candidate_idx
    ON resume_fingerprints (organization_id, business_unit_id, candidate_id);

-- One row for each public intake submission. It goes with the submission on every path that
-- deletes one; the hourly sweep deletes it once it is older than 72 hours.
CREATE TABLE intake_network_marks (
    submission_id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid NOT NULL,
    network_bucket bytea NOT NULL CHECK (octet_length(network_bucket) = 32),
    created_at timestamptz NOT NULL,
    FOREIGN KEY (organization_id, submission_id)
        REFERENCES application_submissions (organization_id, id) ON DELETE CASCADE,
    FOREIGN KEY (organization_id, business_unit_id)
        REFERENCES business_units (organization_id, id)
);

CREATE INDEX intake_network_marks_bucket_idx
    ON intake_network_marks (organization_id, business_unit_id, network_bucket, created_at);
CREATE INDEX intake_network_marks_sweep_idx ON intake_network_marks (created_at);

CREATE TABLE spam_clusters (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid NOT NULL,
    status text NOT NULL CHECK (status IN ('open', 'confirmed_spam', 'dismissed', 'merged')),
    -- The members' composite reference carries it, so their copy cannot drift.
    is_open boolean NOT NULL,
    merged_into_id uuid,
    reasons text[] NOT NULL
        CHECK (cardinality(reasons) >= 1
               AND reasons <@ ARRAY['near_duplicate_resume', 'network_burst',
                                    'application_burst', 'matches_confirmed_spam']),
    revision integer NOT NULL CHECK (revision >= 1),
    member_count integer NOT NULL CHECK (member_count BETWEEN 0 AND 500),
    candidate_count integer NOT NULL CHECK (candidate_count >= 0),
    job_count integer NOT NULL CHECK (job_count >= 0),
    first_member_at timestamptz NOT NULL,
    last_member_at timestamptz NOT NULL,
    reviewed_by uuid,
    reviewed_at timestamptz,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    CHECK (is_open = (status = 'open')),
    CHECK ((status = 'merged') = (merged_into_id IS NOT NULL)),
    CHECK ((status IN ('confirmed_spam', 'dismissed')) = (reviewed_at IS NOT NULL)),
    CHECK ((status IN ('confirmed_spam', 'dismissed')) = (reviewed_by IS NOT NULL)),
    UNIQUE (organization_id, business_unit_id, id),
    UNIQUE (organization_id, business_unit_id, id, is_open),
    FOREIGN KEY (organization_id, business_unit_id)
        REFERENCES business_units (organization_id, id),
    FOREIGN KEY (organization_id, business_unit_id, merged_into_id)
        REFERENCES spam_clusters (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, reviewed_by) REFERENCES users (organization_id, id)
);

CREATE INDEX spam_clusters_list_idx
    ON spam_clusters (organization_id, business_unit_id, status, last_member_at DESC, id DESC);

CREATE TABLE spam_cluster_members (
    cluster_id uuid NOT NULL,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid NOT NULL,
    application_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    job_id uuid NOT NULL,
    cluster_open boolean NOT NULL,
    reasons text[] NOT NULL
        CHECK (cardinality(reasons) >= 1
               AND reasons <@ ARRAY['near_duplicate_resume', 'network_burst',
                                    'application_burst', 'matches_confirmed_spam']),
    similarity smallint CHECK (similarity BETWEEN 0 AND 64),
    added_at timestamptz NOT NULL,
    outcome text CHECK (outcome IN ('rejected', 'kept')),
    confirmed_spam_evidence boolean NOT NULL DEFAULT false,
    PRIMARY KEY (cluster_id, application_id),
    FOREIGN KEY (organization_id, business_unit_id, cluster_id, cluster_open)
        REFERENCES spam_clusters (organization_id, business_unit_id, id, is_open)
        ON UPDATE CASCADE,
    FOREIGN KEY (organization_id, business_unit_id, job_id, application_id)
        REFERENCES applications (organization_id, business_unit_id, job_id, id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id, application_id)
        REFERENCES applications (organization_id, business_unit_id, candidate_id, id)
);

-- An application is in at most one open cluster.
CREATE UNIQUE INDEX spam_cluster_members_open_idx
    ON spam_cluster_members (organization_id, application_id) WHERE cluster_open;
CREATE INDEX spam_cluster_members_page_idx
    ON spam_cluster_members (organization_id, business_unit_id, cluster_id, added_at,
                             application_id);
CREATE INDEX spam_cluster_members_application_idx
    ON spam_cluster_members (organization_id, application_id);
CREATE INDEX spam_cluster_members_candidate_idx
    ON spam_cluster_members (organization_id, business_unit_id, candidate_id);
CREATE INDEX spam_cluster_members_job_idx
    ON spam_cluster_members (organization_id, business_unit_id, job_id) WHERE cluster_open;

-- One row for each review. Append-only (ADR 0004 §3).
CREATE TABLE spam_cluster_reviews (
    id uuid PRIMARY KEY,
    cluster_id uuid NOT NULL,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    business_unit_id uuid NOT NULL,
    decision text NOT NULL CHECK (decision IN ('confirm_spam', 'dismiss')),
    revision integer NOT NULL CHECK (revision >= 1),
    reviewed_by uuid NOT NULL,
    rejected_count integer NOT NULL CHECK (rejected_count >= 0),
    kept_count integer NOT NULL CHECK (kept_count >= 0),
    bulk_move_ids uuid[] NOT NULL,
    reviewed_at timestamptz NOT NULL,
    UNIQUE (organization_id, cluster_id),
    FOREIGN KEY (organization_id, business_unit_id, cluster_id)
        REFERENCES spam_clusters (organization_id, business_unit_id, id),
    FOREIGN KEY (organization_id, reviewed_by) REFERENCES users (organization_id, id)
);

REVOKE UPDATE, DELETE, TRUNCATE ON spam_cluster_reviews FROM PUBLIC;
DO $$
DECLARE
    grantee_name text;
BEGIN
    FOR grantee_name IN
        SELECT DISTINCT g.grantee
        FROM information_schema.role_table_grants g
        WHERE g.table_schema = current_schema()
          AND g.table_name = 'spam_cluster_reviews'
          AND g.privilege_type IN ('UPDATE', 'DELETE', 'TRUNCATE')
          AND g.grantee <> 'PUBLIC'
          AND g.grantee <> (SELECT pg_get_userbyid(c.relowner)
                            FROM pg_class c WHERE c.oid = 'spam_cluster_reviews'::regclass)
    LOOP
        EXECUTE format('REVOKE UPDATE, DELETE, TRUNCATE ON spam_cluster_reviews FROM %I',
                       grantee_name);
    END LOOP;
END
$$;

CREATE TRIGGER spam_cluster_reviews_append_only
    BEFORE UPDATE OR DELETE ON spam_cluster_reviews
    FOR EACH ROW EXECUTE FUNCTION talvoro_append_only();
CREATE TRIGGER spam_cluster_reviews_no_truncate
    BEFORE TRUNCATE ON spam_cluster_reviews
    FOR EACH STATEMENT EXECUTE FUNCTION talvoro_append_only();

DO $$
DECLARE
    table_name text;
BEGIN
    FOREACH table_name IN ARRAY ARRAY['resume_fingerprints', 'intake_network_marks',
        'spam_clusters', 'spam_cluster_members', 'spam_cluster_reviews']
    LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', table_name);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', table_name);
        EXECUTE format(
            'CREATE POLICY tenant_isolation ON %I
                 USING (organization_id = (SELECT talvoro_current_organization())
                        OR (SELECT talvoro_system_access()))
                 WITH CHECK (organization_id = (SELECT talvoro_current_organization())
                             OR (SELECT talvoro_system_access()))',
            table_name);
    END LOOP;
END
$$;
