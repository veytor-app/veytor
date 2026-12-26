-- Must be the first statement. The backfill has to see every write that committed while CREATE
-- TRIGGER waited for its lock.
SET TRANSACTION ISOLATION LEVEL READ COMMITTED;

-- Stored ranking state (ADR 0016 A11, resume matching spec §6.8). One row per application holds
-- the facts the ranking decides from, never the answer "scored" or "pending": that also changes
-- with the clock, the notice minimum and the job, which the read compares. Triggers write the
-- rows in the writer's transaction, so no writer can forget them. A stored row never proves
-- consent: every page row is checked again with the full rule.

-- Whether the document came under an address the candidate no longer holds. SQL cannot check the
-- address digest, so Rust writes it under the candidate lock. A null reads as a previous address
-- on the channels that carry one, and a worker task fills it.
ALTER TABLE candidate_documents ADD COLUMN under_previous_address boolean;

CREATE INDEX candidate_documents_unchecked_address_idx
    ON candidate_documents (organization_id, business_unit_id, candidate_id)
    WHERE under_previous_address IS NULL AND channel IN ('fast_apply', 'inbound_email');

CREATE TABLE application_ranking_states (
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    application_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    application_created_at timestamptz NOT NULL,
    -- The latest `ai_scoring` row when it is a grant and no erasure is scheduled.
    grant_id uuid,
    grant_expires_at timestamptz,
    grant_notice_version integer,
    -- The resume the application is scored from, and its scoring parse.
    document_id uuid,
    parse_id uuid,
    parse_status text,
    parse_grant_id uuid,
    -- Copied from the evaluation: what makes it current, its order key and its subscores.
    eval_parse_id uuid,
    eval_grant_id uuid,
    eval_settings_version integer,
    eval_criteria_digest bytea,
    eval_config_digest text,
    overall_skill_sim integer,
    recent_skill_sim integer,
    seniority_fit integer,
    fit_raw integer,
    score_halves integer,
    -- The inputs digests of the calls that ended with no result.
    failed_inputs text[] NOT NULL DEFAULT '{}',
    PRIMARY KEY (organization_id, application_id),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id, application_id)
        REFERENCES applications (organization_id, business_unit_id, candidate_id, id)
        ON DELETE CASCADE
);

CREATE INDEX application_ranking_states_candidate_idx
    ON application_ranking_states (organization_id, candidate_id, application_id);

-- A row is settled when its parse and evaluation are of the grant it holds, so only the job can
-- make its score stale. The ranking statements repeat that condition as written here.

-- The job's rows by application.
CREATE INDEX application_ranking_states_job_idx
    ON application_ranking_states (organization_id, job_id, application_id);

-- The pending count, first way: the row's own facts leave it open.
CREATE INDEX application_ranking_states_open_idx
    ON application_ranking_states (organization_id, job_id, application_id)
    INCLUDE (business_unit_id, grant_id, grant_expires_at, grant_notice_version, document_id,
             parse_id, parse_status, parse_grant_id, eval_parse_id, failed_inputs)
    WHERE grant_id IS NOT NULL AND document_id IS NOT NULL
          AND parse_status IS DISTINCT FROM 'failed'
          AND (parse_status = 'succeeded' AND parse_grant_id = grant_id
               AND eval_parse_id = parse_id AND eval_grant_id = grant_id) IS NOT TRUE;

-- The stored order of the settled rows. It also serves the preview and, around the job's current
-- values, the pending count's second way.
CREATE INDEX application_ranking_states_order_idx
    ON application_ranking_states (organization_id, job_id, eval_settings_version,
                                   eval_criteria_digest, eval_config_digest, fit_raw DESC,
                                   application_created_at, application_id)
    INCLUDE (business_unit_id, grant_id, grant_expires_at, grant_notice_version, document_id,
             parse_id, parse_status, parse_grant_id, eval_parse_id, eval_grant_id,
             overall_skill_sim, recent_skill_sim, seniority_fit, score_halves, failed_inputs)
    WHERE parse_status = 'succeeded' AND parse_grant_id = grant_id
          AND eval_parse_id = parse_id AND eval_grant_id = grant_id;

-- The not-scored page: each way a row is listed for its own facts, and the two ways a grant stops
-- counting without a write.
CREATE INDEX application_ranking_states_unscored_idx
    ON application_ranking_states (organization_id, job_id, application_id)
    WHERE grant_id IS NULL OR document_id IS NULL OR parse_status = 'failed'
          OR failed_inputs <> '{}';
CREATE INDEX application_ranking_states_expiry_idx
    ON application_ranking_states (organization_id, job_id, grant_expires_at)
    WHERE grant_expires_at IS NOT NULL;
CREATE INDEX application_ranking_states_notice_idx
    ON application_ranking_states (organization_id, job_id, grant_notice_version)
    WHERE grant_id IS NOT NULL;

ALTER TABLE application_ranking_states ENABLE ROW LEVEL SECURITY;
ALTER TABLE application_ranking_states FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON application_ranking_states
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));

-- Computes the rows of every application of the candidates from their sources. It first locks the
-- rows they have, in application order, and then computes in a new statement, so the second of two
-- writers sees what the first committed. An anonymized candidate keeps blank rows.
CREATE FUNCTION public.veytor_refresh_ranking_states(p_organization uuid, p_candidates uuid[])
    RETURNS void
    LANGUAGE plpgsql VOLATILE SECURITY INVOKER SET search_path = pg_catalog, public
    AS $$
BEGIN
    PERFORM 1 FROM public.application_ranking_states
    WHERE organization_id = p_organization AND candidate_id = ANY(p_candidates)
    ORDER BY application_id
    FOR UPDATE;

    INSERT INTO public.application_ranking_states AS s
    SELECT a.organization_id, a.business_unit_id, a.job_id, a.id, a.candidate_id, a.created_at,
        g.id, g.expires_at, g.notice_version,
        d.id, p.id, p.status, p.consent_grant_id,
        e.resume_parse_id, e.consent_grant_id, e.settings_version, e.criteria_digest,
        e.config_digest, e.overall_skill_sim, e.recent_skill_sim, e.seniority_fit, e.fit_raw,
        e.score_halves, coalesce(f.inputs, '{}')
    FROM public.applications a
    -- LATERAL with LIMIT keeps the whole key in the index condition. A transaction that has just
    -- filled the tables has no statistics, and a plain join then reads every candidate of the
    -- organization for each application.
    JOIN LATERAL (
        SELECT c.anonymized_at
        FROM public.candidates c
        WHERE c.organization_id = a.organization_id AND c.business_unit_id = a.business_unit_id
          AND c.id = a.candidate_id
        LIMIT 1
    ) c ON true
    LEFT JOIN LATERAL (
        SELECT l.id, l.expires_at, l.notice_version
        FROM (
            SELECT n.id, n.action, n.expires_at, n.notice_version
            FROM public.privacy_consents n
            WHERE n.organization_id = a.organization_id
              AND n.business_unit_id = a.business_unit_id
              AND n.candidate_id = a.candidate_id AND n.purpose = 'ai_scoring'
            ORDER BY n.occurred_at DESC
            LIMIT 1
        ) l
        WHERE l.action = 'granted' AND c.anonymized_at IS NULL
          AND NOT EXISTS (
              SELECT 1 FROM public.privacy_requests r
              WHERE r.organization_id = a.organization_id
                AND r.business_unit_id = a.business_unit_id
                AND r.candidate_id = a.candidate_id
                AND r.kind = 'erasure' AND r.status = 'scheduled')
    ) g ON true
    LEFT JOIN LATERAL (
        SELECT d.id
        FROM public.candidate_documents d
        LEFT JOIN public.application_submissions u
            ON u.organization_id = d.organization_id AND u.business_unit_id = d.business_unit_id
            AND u.document_id = d.id
        WHERE d.organization_id = a.organization_id AND d.business_unit_id = a.business_unit_id
          AND d.candidate_id = a.candidate_id
          AND (d.application_id = a.id OR d.id = a.resume_document_id)
          AND d.kind = 'resume' AND d.review_status = 'accepted'
          AND (d.channel <> 'fast_apply' OR u.confirmed_at IS NOT NULL)
          AND (d.channel NOT IN ('fast_apply', 'inbound_email')
               OR d.under_previous_address IS FALSE)
          AND c.anonymized_at IS NULL
        ORDER BY (d.id = a.resume_document_id) IS TRUE DESC, d.created_at DESC, d.id DESC
        LIMIT 1
    ) d ON true
    LEFT JOIN LATERAL (
        SELECT p.id, p.status, p.consent_grant_id
        FROM public.resume_parses p
        WHERE p.organization_id = a.organization_id AND p.business_unit_id = a.business_unit_id
          AND p.document_id = d.id
        ORDER BY (p.status = 'succeeded') DESC, p.created_at DESC, p.id DESC
        LIMIT 1
    ) p ON true
    LEFT JOIN LATERAL (
        SELECT e.resume_parse_id, e.consent_grant_id, e.settings_version, e.criteria_digest,
            e.config_digest, e.overall_skill_sim, e.recent_skill_sim, e.seniority_fit, e.fit_raw,
            e.score_halves
        FROM public.application_fit_evaluations e
        WHERE e.organization_id = a.organization_id AND e.business_unit_id = a.business_unit_id
          AND e.application_id = a.id AND c.anonymized_at IS NULL
        LIMIT 1
    ) e ON true
    LEFT JOIN LATERAL (
        SELECT array_agg(DISTINCT l.details ->> 'inputs') AS inputs
        FROM public.audit_logs l
        WHERE l.organization_id = a.organization_id AND l.business_unit_id = a.business_unit_id
          AND l.subject ->> 'kind' = 'candidate' AND l.subject ->> 'id' = a.candidate_id::text
          AND l.action = 'ai.failed_after_call' AND l.details ->> 'application_id' = a.id::text
          AND l.details ->> 'inputs' IS NOT NULL AND c.anonymized_at IS NULL
    ) f ON true
    WHERE a.organization_id = p_organization AND a.candidate_id = ANY(p_candidates)
    ORDER BY a.id
    ON CONFLICT (organization_id, application_id) DO UPDATE SET
        (grant_id, grant_expires_at, grant_notice_version, document_id, parse_id, parse_status,
         parse_grant_id, eval_parse_id, eval_grant_id, eval_settings_version,
         eval_criteria_digest, eval_config_digest, overall_skill_sim, recent_skill_sim,
         seniority_fit, fit_raw, score_halves, failed_inputs)
        = (EXCLUDED.grant_id, EXCLUDED.grant_expires_at, EXCLUDED.grant_notice_version,
           EXCLUDED.document_id, EXCLUDED.parse_id, EXCLUDED.parse_status,
           EXCLUDED.parse_grant_id, EXCLUDED.eval_parse_id, EXCLUDED.eval_grant_id,
           EXCLUDED.eval_settings_version, EXCLUDED.eval_criteria_digest,
           EXCLUDED.eval_config_digest, EXCLUDED.overall_skill_sim, EXCLUDED.recent_skill_sim,
           EXCLUDED.seniority_fit, EXCLUDED.fit_raw, EXCLUDED.score_halves,
           EXCLUDED.failed_inputs)
    WHERE s IS DISTINCT FROM EXCLUDED;
END
$$;

-- For the statements that change many rows at once: one refresh per organization.
CREATE FUNCTION public.veytor_refresh_ranking_states_of_rows() RETURNS trigger
    LANGUAGE plpgsql SECURITY INVOKER SET search_path = pg_catalog, public
    AS $$
BEGIN
    PERFORM public.veytor_refresh_ranking_states(organization_id, array_agg(DISTINCT candidate_id))
    FROM changed_rows
    WHERE candidate_id IS NOT NULL
    GROUP BY organization_id;
    RETURN NULL;
END
$$;

CREATE FUNCTION public.veytor_refresh_ranking_states_of_row() RETURNS trigger
    LANGUAGE plpgsql SECURITY INVOKER SET search_path = pg_catalog, public
    AS $$
BEGIN
    PERFORM public.veytor_refresh_ranking_states(NEW.organization_id, ARRAY[NEW.candidate_id]);
    RETURN NULL;
END
$$;

-- A new address makes every answer about the old one unknown, whoever wrote it.
CREATE FUNCTION public.veytor_forget_checked_addresses() RETURNS trigger
    LANGUAGE plpgsql SECURITY INVOKER SET search_path = pg_catalog, public
    AS $$
BEGIN
    UPDATE public.candidate_documents SET under_previous_address = NULL
    WHERE organization_id = NEW.organization_id AND business_unit_id = NEW.business_unit_id
      AND candidate_id = NEW.id AND under_previous_address IS NOT NULL;
    PERFORM public.veytor_refresh_ranking_states(NEW.organization_id, ARRAY[NEW.id]);
    RETURN NULL;
END
$$;

CREATE FUNCTION public.veytor_refresh_ranking_states_of_candidate() RETURNS trigger
    LANGUAGE plpgsql SECURITY INVOKER SET search_path = pg_catalog, public
    AS $$
BEGIN
    PERFORM public.veytor_refresh_ranking_states(NEW.organization_id, ARRAY[NEW.id]);
    RETURN NULL;
END
$$;

-- The triggers come before the backfill, so that no write is missed.
CREATE TRIGGER applications_ranking_insert AFTER INSERT ON applications
    REFERENCING NEW TABLE AS changed_rows
    FOR EACH STATEMENT EXECUTE FUNCTION public.veytor_refresh_ranking_states_of_rows();
-- Named column: a stage move writes no state row.
CREATE TRIGGER applications_ranking_update AFTER UPDATE OF resume_document_id ON applications
    FOR EACH ROW WHEN (OLD.resume_document_id IS DISTINCT FROM NEW.resume_document_id)
    EXECUTE FUNCTION public.veytor_refresh_ranking_states_of_row();

DO $$
DECLARE
    source_table text;
    event text;
BEGIN
    FOREACH source_table IN ARRAY ARRAY['candidate_documents', 'application_submissions',
        'resume_parses', 'privacy_consents', 'privacy_requests', 'application_fit_evaluations']
    LOOP
        FOREACH event IN ARRAY ARRAY['INSERT', 'UPDATE', 'DELETE']
        LOOP
            EXECUTE format(
                'CREATE TRIGGER %I AFTER %s ON %I REFERENCING %s TABLE AS changed_rows
                     FOR EACH STATEMENT
                     EXECUTE FUNCTION public.veytor_refresh_ranking_states_of_rows()',
                source_table || '_ranking_' || lower(event), event, source_table,
                CASE WHEN event = 'DELETE' THEN 'OLD' ELSE 'NEW' END);
        END LOOP;
    END LOOP;
END
$$;

CREATE TRIGGER candidates_ranking_address AFTER UPDATE OF email, phone ON candidates
    FOR EACH ROW WHEN (OLD.email IS DISTINCT FROM NEW.email OR OLD.phone IS DISTINCT FROM NEW.phone)
    EXECUTE FUNCTION public.veytor_forget_checked_addresses();
CREATE TRIGGER candidates_ranking_anonymized AFTER UPDATE OF anonymized_at ON candidates
    FOR EACH ROW WHEN (OLD.anonymized_at IS DISTINCT FROM NEW.anonymized_at)
    EXECUTE FUNCTION public.veytor_refresh_ranking_states_of_candidate();

-- Both the source and target force RLS. System scope lasts only for the migration transaction.
SELECT set_config('talvoro.system_access', 'on', true);

SELECT public.veytor_refresh_ranking_states(organization_id, array_agg(DISTINCT candidate_id))
FROM applications
GROUP BY organization_id;
