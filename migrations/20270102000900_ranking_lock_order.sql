-- Computes the rows of every application of the candidates from their sources. It first locks the
-- rows they have, in candidate and application order, and then computes in a new statement, so the
-- second of two writers sees what the first committed. An anonymized candidate keeps blank rows.
--
-- That is the order of the index on the candidate. Ordered by application alone, a planner without
-- statistics of the organization walks the primary key and reads every row of the organization.
CREATE OR REPLACE FUNCTION public.veytor_refresh_ranking_states(p_organization uuid, p_candidates uuid[])
    RETURNS void
    LANGUAGE plpgsql VOLATILE SECURITY INVOKER SET search_path = pg_catalog, public
    AS $$
BEGIN
    PERFORM 1 FROM public.application_ranking_states
    WHERE organization_id = p_organization AND candidate_id = ANY(p_candidates)
    ORDER BY candidate_id, application_id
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
    ORDER BY a.candidate_id, a.id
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
