sem AS (
    -- The index serves the order by distance alone, so ties are broken outside. Eligibility is
    -- a scalar subquery: the planner cannot turn it into a join that sorts exactly instead.
    SELECT p.candidate_id, row_number() OVER (ORDER BY nearest.distance, p.candidate_id) AS rnk
    FROM (
        SELECT e.talent_profile_id, e.embedding::{cast} <=> $16::text::{cast} AS distance
        FROM talent_profile_embeddings e
        WHERE /*tenant*/e.organization_id = $1 AND e.business_unit_id = $2
          AND e.config_digest = $17 AND e.dimensions = {dimensions}
          AND COALESCE((SELECT true FROM eligible el
                        WHERE el.profile_id = e.talent_profile_id AND {consented}), false)
        ORDER BY distance
        LIMIT $25
    ) nearest
    JOIN talent_profiles p ON /*tenant*/p.organization_id = $1
        AND p.id = nearest.talent_profile_id
),
