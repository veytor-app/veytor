-- What the dashboards read beyond the pipeline board's dataset (scenarios/pipeline-board/seed.sql,
-- loaded first). Every value derives from the rows of that seed, never from a clock or a random
-- function.

-- History: every application entered `applied` when it was created, and, unless it is still
-- there, moved to its current stage after that.
INSERT INTO stage_transitions (id, organization_id, business_unit_id, job_id, application_id,
                               from_stage_id, to_stage_id, moved_by, moved_at)
SELECT md5('ats-load:created:' || a.id)::uuid, a.organization_id, a.business_unit_id, a.job_id, a.id,
       NULL, s.id, a.created_by, a.created_at
FROM applications a
JOIN pipeline_stages s ON s.job_id = a.job_id AND s.default_key = 'applied'
WHERE a.organization_id = md5('ats-load:org')::uuid;

INSERT INTO stage_transitions (id, organization_id, business_unit_id, job_id, application_id,
                               from_stage_id, to_stage_id, moved_by, moved_at)
SELECT md5('ats-load:moved:' || a.id)::uuid, a.organization_id, a.business_unit_id, a.job_id, a.id,
       s.id, a.current_stage_id, a.created_by,
       greatest(a.stage_entered_at, a.created_at) + interval '1 second'
FROM applications a
JOIN pipeline_stages s ON s.job_id = a.job_id AND s.default_key = 'applied'
WHERE a.organization_id = md5('ats-load:org')::uuid AND a.current_stage_id <> s.id;

-- Every job was approved once and has an open and a filled opening.
INSERT INTO job_approvals (id, organization_id, business_unit_id, job_id, submitted_by,
                           submitted_at, headcount, currency, rules_version, decision, decided_by,
                           decided_at)
SELECT md5('ats-load:approval:' || j.id)::uuid, j.organization_id, j.business_unit_id, j.id,
       j.created_by, j.created_at, 2, 'USD', '1', 'approved', j.created_by, j.created_at
FROM jobs j WHERE j.organization_id = md5('ats-load:org')::uuid;

INSERT INTO job_openings (id, organization_id, business_unit_id, job_id, status, created_at,
                          filled_at)
SELECT md5('ats-load:opening:' || j.id || ':' || o.status)::uuid, j.organization_id,
       j.business_unit_id, j.id, o.status, j.created_at,
       CASE WHEN o.status = 'filled' THEN j.created_at + interval '30 days' END
FROM jobs j CROSS JOIN (VALUES ('open'), ('filled')) AS o (status)
WHERE j.organization_id = md5('ats-load:org')::uuid;

-- One candidate in five granted `ai_scoring` and `talent_pool`, and one in a hundred asked for an
-- export.
WITH numbered AS (
    SELECT id, organization_id, business_unit_id, created_at,
           row_number() OVER (ORDER BY id) AS n
    FROM candidates WHERE organization_id = md5('ats-load:org')::uuid
)
INSERT INTO privacy_consents (id, organization_id, business_unit_id, candidate_id, purpose, action,
                              notice_pack_id, notice_version, notice_sha256, locale, source,
                              expires_at, occurred_at)
SELECT md5('ats-load:consent:' || c.id || ':' || p.purpose)::uuid, c.organization_id,
       c.business_unit_id, c.id, p.purpose, 'granted', 'us', 100, repeat('a', 64), 'en-US',
       'portal', timestamptz '2028-01-01 00:00:00+00', c.created_at
FROM numbered c CROSS JOIN (VALUES ('ai_scoring'), ('talent_pool')) AS p (purpose)
WHERE c.n % 5 = 0;

WITH numbered AS (
    SELECT id, organization_id, business_unit_id, created_at,
           row_number() OVER (ORDER BY id) AS n
    FROM candidates WHERE organization_id = md5('ats-load:org')::uuid
)
INSERT INTO privacy_requests (id, organization_id, business_unit_id, candidate_id, kind, status,
                              requested_by, due_at, created_at, completed_at)
SELECT md5('ats-load:request:' || id)::uuid, organization_id, business_unit_id, id, 'export',
       'completed', 'candidate', created_at + interval '30 days', created_at,
       created_at + interval '1 day'
FROM numbered WHERE n % 100 = 0;
