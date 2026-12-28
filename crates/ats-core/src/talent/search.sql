-- The talent search statement (ADR 0012 section 3), a template. Its semantic branch is the only
-- part that differs between the exact form and the indexed form of each dimension.
--
-- One row per result of the page and its
-- lookahead, or one row with no candidate, always with the branch sizes and the total.
--
-- $1 organization, $2 unit, $3 now, $4 chip keys, $5 minimum years, $6 maximum years,
-- $7 country, $8 latitude, $9 longitude, $10 radius in km, $11 pay ceiling, $12 currency,
-- $13 pay periods of the ceiling in a year, $14 contract types, $15 text query,
-- $16 query vector, $17 configuration digest, $18 dimensions, $19 to $21 the cursor's key,
-- $22 page rows, $23 whether a branch exists, $24 RRF_K, $25 BRANCH_DEPTH, $26 MAX_RESULTS,
-- $27 the job of a rediscovery run.
-- Consent is not part of `eligible`: each order ranks its rows first and then checks both stored
-- grants in rank order until its limit is full, so a search checks the rows it
-- can answer and not the whole pool.
WITH eligible AS NOT MATERIALIZED (
    SELECT p.id AS profile_id, p.candidate_id, p.experience_months, p.text_config,
           p.search_document, p.talent_pool_grant_id, p.ai_scoring_grant_id
    FROM talent_profiles p
    JOIN candidates c ON c.organization_id = p.organization_id
        AND c.business_unit_id = p.business_unit_id AND c.id = p.candidate_id
    WHERE /*tenant*/p.organization_id = $1 AND p.business_unit_id = $2
      AND p.skill_keys @> $4::text[]
      AND ($5::integer IS NULL OR p.experience_months >= 12 * $5)
      AND ($6::integer IS NULL OR p.experience_months < 12 * ($6 + 1))
      AND ($7::text IS NULL OR p.country_code = $7)
      AND ($10::double precision IS NULL
           OR talvoro_haversine_km($8, $9, p.latitude, p.longitude) <= $10)
      -- An unstated preference passes: only a known mismatch hides a candidate.
      AND ($11::bigint IS NULL OR c.desired_pay_min_cents IS NULL
           OR (c.desired_pay_currency = $12
               AND c.desired_pay_min_cents * CASE c.desired_pay_period
                       WHEN 'year' THEN 1 WHEN 'month' THEN 12 WHEN 'week' THEN 52
                       WHEN 'day' THEN 260 WHEN 'hour' THEN 2080 END
                   <= $11 * $13::bigint))
      AND (cardinality($14::text[]) = 0 OR cardinality(c.desired_contract_types) = 0
           OR c.desired_contract_types && $14)
      -- A rediscovery run leaves out who applied to its job or was decided on for it.
      AND ($27::uuid IS NULL
           OR (NOT EXISTS (SELECT 1 FROM applications a
                   WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2
                     AND a.job_id = $27 AND a.candidate_id = p.candidate_id)
               AND NOT EXISTS (SELECT 1 FROM rediscovery_suggestions r
                   WHERE /*tenant*/r.organization_id = $1 AND r.business_unit_id = $2
                     AND r.job_id = $27 AND r.candidate_id = p.candidate_id
                     AND r.status IN ('added', 'dismissed'))))
),
{semantic}txt AS (
    SELECT candidate_id, row_number() OVER (ORDER BY score DESC, candidate_id) AS rnk
    FROM (
        SELECT candidate_id, score
        FROM (
            SELECT candidate_id, talent_pool_grant_id, ai_scoring_grant_id,
                   ts_rank_cd('{0.1,0.2,0.4,1.0}'::real[], search_document,
                       talvoro_or_tsquery(text_config::regconfig, $15), 33) AS score
            FROM eligible
            -- One arm per configuration.
            WHERE (text_config = 'english'
                   AND search_document @@ talvoro_or_tsquery('english', $15))
               OR (text_config = 'portuguese'
                   AND search_document @@ talvoro_or_tsquery('portuguese', $15))
               OR (text_config = 'simple'
                   AND search_document @@ talvoro_or_tsquery('simple', $15))
            ORDER BY score DESC, candidate_id
            OFFSET 0 -- keeps the consent check above the sort
        ) ranked
        WHERE {consented}
        ORDER BY score DESC, candidate_id
        LIMIT $25
    ) matching
),
-- The order of a search with no branch: experience.
plain AS (
    SELECT candidate_id, experience_months
    FROM (
        SELECT candidate_id, talent_pool_grant_id, ai_scoring_grant_id, experience_months
        FROM eligible
        WHERE NOT $23
        ORDER BY experience_months DESC, candidate_id
        OFFSET 0
    ) ranked
    WHERE {consented}
    ORDER BY experience_months DESC, candidate_id
    LIMIT $26
),
ordered AS (
    SELECT keyed.*, row_number() OVER (ORDER BY k1 DESC, k2, candidate_id) AS pos
    FROM (
        SELECT candidate_id,
               COALESCE(1000000000::bigint / ($24::bigint + sem.rnk), 0)
                   + COALESCE(1000000000::bigint / ($24::bigint + txt.rnk), 0) AS k1,
               LEAST(sem.rnk, txt.rnk) AS k2, sem.rnk AS sem_rnk, txt.rnk AS txt_rnk
        FROM sem FULL JOIN txt USING (candidate_id)
        UNION ALL
        SELECT candidate_id, experience_months::bigint, 0::bigint, NULL, NULL
        FROM plain
    ) keyed
    ORDER BY pos
    LIMIT $26
),
meta AS (
    SELECT (SELECT count(*) FROM sem) AS sem_n, (SELECT count(*) FROM txt) AS txt_n,
           (SELECT count(*) FROM ordered) AS total
)
SELECT meta.sem_n, meta.txt_n, meta.total, o.candidate_id, o.pos, o.k1, o.k2, o.sem_rnk,
       o.txt_rnk, p.experience_months, p.ai_scoring_grant_id, p.talent_pool_grant_id,
       CASE WHEN o.sem_rnk IS NOT NULL THEN e.embedding <=> $16::text::vector END AS distance
FROM meta
LEFT JOIN (
    SELECT * FROM ordered
    WHERE $19::bigint IS NULL OR k1 < $19
       OR (k1 = $19 AND (k2 > $20 OR (k2 = $20 AND candidate_id > $21::uuid)))
) o ON true
LEFT JOIN talent_profiles p ON /*tenant*/p.organization_id = $1 AND p.business_unit_id = $2
    AND p.candidate_id = o.candidate_id
LEFT JOIN talent_profile_embeddings e ON /*tenant*/e.organization_id = $1
    AND e.talent_profile_id = p.id AND e.config_digest = $17 AND e.dimensions = $18
ORDER BY o.pos
LIMIT $22
