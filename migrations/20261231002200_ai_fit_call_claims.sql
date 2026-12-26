-- Must be the first statement, as in 20261231001200.
SET TRANSACTION ISOLATION LEVEL READ COMMITTED;

-- The paid AI calls of a score or an explanation (resume matching spec §§7.6, 7.7). A claim is
-- counted and committed before the call, so a result that cannot be saved is not bought without a
-- limit. One row per application, purpose and input hash; it holds no candidate text.
CREATE TABLE ai_fit_call_claims (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    candidate_id uuid NOT NULL,
    application_id uuid NOT NULL,
    purpose text NOT NULL CHECK (purpose IN ('fit.embed', 'fit.explain')),
    input_hash bytea NOT NULL CHECK (octet_length(input_hash) = 32),
    calls integer NOT NULL CHECK (calls BETWEEN 0 AND 5),
    -- When the last call was claimed. Null lets the next claim pass at once.
    claimed_at timestamptz,
    UNIQUE (organization_id, application_id, purpose, input_hash),
    FOREIGN KEY (organization_id, business_unit_id, candidate_id, application_id)
        REFERENCES applications (organization_id, business_unit_id, candidate_id, id)
        ON DELETE CASCADE
);

CREATE INDEX ai_fit_call_claims_candidate_idx
    ON ai_fit_call_claims (organization_id, business_unit_id, candidate_id);

ALTER TABLE ai_fit_call_claims ENABLE ROW LEVEL SECURITY;
ALTER TABLE ai_fit_call_claims FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON ai_fit_call_claims
    USING (organization_id = (SELECT talvoro_current_organization())
           OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization())
           OR (SELECT talvoro_system_access()));

-- Whether another call may be claimed now: fewer than 5 so far, and after call n a wait of
-- 50 minutes x 2^(n-1). The claim and the hourly sweep both ask this.
CREATE FUNCTION public.veytor_fit_claim_open(p_calls integer, p_claimed_at timestamptz,
                                             p_now timestamptz)
    RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog
    AS $$
    SELECT p_calls < 5 AND (p_claimed_at IS NULL
        OR p_claimed_at <= p_now - make_interval(mins => 50 * (1 << greatest(p_calls - 1, 0))))
$$;

-- A score's failed inputs are those of its own final failures and of its spent claims. A failed
-- explanation no longer puts a scored row among the not scored.
CREATE OR REPLACE FUNCTION public.veytor_refresh_ranking_states(p_organization uuid, p_candidates uuid[])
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
        SELECT array_agg(DISTINCT x.inputs) AS inputs
        FROM (
            SELECT l.details ->> 'inputs' AS inputs
            FROM public.audit_logs l
            WHERE l.organization_id = a.organization_id AND l.business_unit_id = a.business_unit_id
              AND l.subject ->> 'kind' = 'candidate' AND l.subject ->> 'id' = a.candidate_id::text
              AND l.action = 'ai.failed_after_call' AND l.details ->> 'application_id' = a.id::text
              AND l.details ->> 'feature' = 'fit.score'
              AND l.details ->> 'failure_code' IS DISTINCT FROM 'provider_unavailable'
              AND l.details ->> 'inputs' IS NOT NULL AND c.anonymized_at IS NULL
            UNION ALL
            SELECT encode(k.input_hash, 'hex')
            FROM public.ai_fit_call_claims k
            WHERE k.organization_id = a.organization_id AND k.application_id = a.id
              AND k.purpose = 'fit.embed' AND k.calls >= 5 AND c.anonymized_at IS NULL
        ) x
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

-- A row changes when its fit.embed claims are spent, or stop being so.
CREATE FUNCTION public.veytor_refresh_ranking_states_of_claim() RETURNS trigger
    LANGUAGE plpgsql SECURITY INVOKER SET search_path = pg_catalog, public
    AS $$
BEGIN
    PERFORM public.veytor_refresh_ranking_states(OLD.organization_id, ARRAY[OLD.candidate_id]);
    RETURN NULL;
END
$$;

CREATE TRIGGER ai_fit_call_claims_ranking_update AFTER UPDATE OF calls ON ai_fit_call_claims
    FOR EACH ROW WHEN (NEW.purpose = 'fit.embed' AND (OLD.calls >= 5) IS DISTINCT FROM (NEW.calls >= 5))
    EXECUTE FUNCTION public.veytor_refresh_ranking_states_of_claim();
CREATE TRIGGER ai_fit_call_claims_ranking_delete AFTER DELETE ON ai_fit_call_claims
    FOR EACH ROW WHEN (OLD.purpose = 'fit.embed' AND OLD.calls >= 5)
    EXECUTE FUNCTION public.veytor_refresh_ranking_states_of_claim();

-- Both the source and target force RLS. System scope lasts only for the migration transaction.
SELECT set_config('talvoro.system_access', 'on', true);

SELECT public.veytor_refresh_ranking_states(organization_id, array_agg(DISTINCT candidate_id))
FROM application_ranking_states
WHERE failed_inputs <> '{}'
GROUP BY organization_id;
