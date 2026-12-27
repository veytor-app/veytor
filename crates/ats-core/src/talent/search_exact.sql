sem AS (
    SELECT candidate_id, row_number() OVER (ORDER BY distance, candidate_id) AS rnk
    FROM (
        SELECT candidate_id, distance
        FROM (
            SELECT el.candidate_id, el.talent_pool_grant_id, el.ai_scoring_grant_id,
                   e.embedding <=> $16::text::vector AS distance
            FROM eligible el
            JOIN talent_profile_embeddings e ON e.talent_profile_id = el.profile_id
            WHERE /*tenant*/e.organization_id = $1 AND e.business_unit_id = $2
              AND e.config_digest = $17 AND e.dimensions = $18 AND $16::text IS NOT NULL
            ORDER BY distance, el.candidate_id
            OFFSET 0 -- keeps the consent check above the sort
        ) ranked
        WHERE {consented}
        ORDER BY distance, candidate_id
        LIMIT $25
    ) nearest
),
