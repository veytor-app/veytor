-- The pipeline board scenario's reference dataset (docs/specs/pipeline-and-scorecards.md §7.9).
--
-- Every value derives from the row index, never from a clock or a random function, so every run
-- seeds the same rows. Identifiers are `md5(<label>)::uuid`; timestamps are the fixed base below
-- plus whole seconds. The runner holds one connection with `talvoro.system_access = 'on'`, as the
-- migrations do, because every table forces row-level security.
--
-- Row index. A job's applications are numbered 0, 1, 2, ... in `created_at` order. The partition of
-- a session is the row index of the large job modulo 50: the session `s` moves the applications of
-- the large job whose row index `i` has `i % 50 = s`. The runner reads the index back as the
-- position in `created_at` order, so it needs no column of its own.

-- The measured organization, its unit and the user issuing the API key.
INSERT INTO organizations (id, slug, name, created_at)
VALUES (md5('ats-load:org')::uuid, 'ats-load-volume', 'Volume Run Organization', timestamptz '2026-01-01 00:00:00+00');

INSERT INTO business_units (id, organization_id, name, country_code, currency_code, distance_unit, created_at)
VALUES (md5('ats-load:unit')::uuid, md5('ats-load:org')::uuid, 'Volume Run Unit', 'US', 'USD', 'mi',
        timestamptz '2026-01-01 00:00:00+00');

INSERT INTO users (id, organization_id, email, display_name, org_role, status, created_at)
VALUES (md5('ats-load:user')::uuid, md5('ats-load:org')::uuid, 'owner@volume.example.test',
        'Volume Owner', 'owner', 'active', timestamptz '2026-01-01 00:00:00+00');

-- Job 0 is the large job; jobs 1 to 50 are the other jobs of the unit.
INSERT INTO jobs (id, organization_id, business_unit_id, status, title, location_country_code,
                  currency, created_by, created_at, updated_at, opened_at)
SELECT md5('ats-load:job:' || j)::uuid, md5('ats-load:org')::uuid, md5('ats-load:unit')::uuid, 'open',
       CASE WHEN j = 0 THEN 'Volume large job' ELSE 'Volume job ' || j END, 'US', 'USD',
       jsonb_build_object('kind', 'user', 'id', md5('ats-load:user')::uuid),
       timestamptz '2026-01-01 00:00:00+00', timestamptz '2026-01-01 00:00:00+00',
       timestamptz '2026-01-01 00:00:00+00'
FROM generate_series(0, 50) AS j;

-- The six default stages of every job (the positions of the migration that created them).
INSERT INTO pipeline_stages (id, organization_id, business_unit_id, job_id, category, default_key,
                             position, created_at, updated_at)
SELECT md5('ats-load:stage:' || j || ':' || defaults.default_key)::uuid, md5('ats-load:org')::uuid,
       md5('ats-load:unit')::uuid, md5('ats-load:job:' || j)::uuid, defaults.category,
       defaults.default_key, defaults.position, timestamptz '2026-01-01 00:00:00+00',
       timestamptz '2026-01-01 00:00:00+00'
FROM generate_series(0, 50) AS j
CROSS JOIN (VALUES
    ('active', 'applied', 'C'),
    ('active', 'screening', 'O'),
    ('active', 'interview', 'b'),
    ('active', 'offer', 'n'),
    ('hired', 'hired', 'x'),
    ('rejected', 'rejected', 'y')
) AS defaults (category, default_key, position);

-- One row per application: (job index j, row index i, stage key, stage_entered_at offset).
--
-- Large job: rows 0 to 99,999 are in screening; the 20,000 after them are 4,000 each in applied,
-- interview, offer, hired, and rejected. Every tenth row (i % 10 = 0) is a tie: the 100 tied rows
-- of the thousand i / 1000 share one stage_entered_at, as a bulk move leaves them. A thousand never
-- crosses a stage boundary, so the 100 tied rows are always in one stage.
--
-- Other jobs: 1,000 rows each, the stage key cycling through the six stages by row index.
CREATE TEMPORARY TABLE ats_load_rows AS
SELECT j, i,
       CASE
           WHEN j = 0 AND i < 100000 THEN 'screening'
           WHEN j = 0 THEN (ARRAY['applied', 'interview', 'offer', 'hired', 'rejected'])[(i - 100000) / 4000 + 1]
           ELSE (ARRAY['applied', 'screening', 'interview', 'offer', 'hired', 'rejected'])[i % 6 + 1]
       END AS stage_key,
       CASE WHEN j = 0 AND i % 10 = 0 THEN (i / 1000) * 1000 ELSE i END AS entered_offset
FROM (
    SELECT 0 AS j, g AS i FROM generate_series(0, 119999) AS g
    UNION ALL
    SELECT j, g FROM generate_series(1, 50) AS j, generate_series(0, 999) AS g
) AS numbered;

-- One candidate per application: names with accented letters, generated emails, no real person.
INSERT INTO candidates (id, organization_id, business_unit_id, full_name, email, created_by,
                        last_activity_at, retention_until, created_at)
SELECT md5('ats-load:candidate:' || j || ':' || i)::uuid, md5('ats-load:org')::uuid,
       md5('ats-load:unit')::uuid,
       (ARRAY['José', 'André', 'Zoë', 'Chloé', 'Søren', 'Åsa', 'Renée', 'Łukasz', 'Ülrich', 'Inês', 'Thaïs', 'Björn'])
           [(i * 7 + j) % 12 + 1]
       || ' ' ||
       (ARRAY['Müller', 'Gonçalves', 'Nuñez', 'Dvořák', 'Çelik', 'Østergaard', 'Lefèvre', 'Škoda', 'Araújo', 'Fernández', 'Håkansson', 'Pérez'])
           [(i * 13 + j * 3) % 12 + 1],
       'candidate-' || j || '-' || i || '@volume.example.test',
       jsonb_build_object('kind', 'user', 'id', md5('ats-load:user')::uuid),
       timestamptz '2026-01-01 00:00:00+00', timestamptz '2028-01-01 00:00:00+00',
       timestamptz '2026-01-01 00:00:00+00' + i * interval '1 second'
FROM ats_load_rows;

-- ADR 0008 §6. The same folded names compete for trigram postings across tenants.
CREATE TEMPORARY TABLE ats_load_peers AS
SELECT n, md5('peer-org:' || n)::uuid AS org, md5('peer-unit:' || n)::uuid AS unit,
       md5('peer-user:' || n)::uuid AS owner_id, timestamptz '2026-01-01 00:00:00+00' AS seeded_at
FROM generate_series(1, 20) AS n;

INSERT INTO organizations (id, slug, name, created_at)
SELECT org, 'ats-load-peer-' || n, 'Search peer ' || n, seeded_at FROM ats_load_peers;
INSERT INTO business_units (id, organization_id, name, country_code, currency_code, distance_unit, created_at)
SELECT unit, org, 'Peer unit', 'US', 'USD', 'mi', seeded_at FROM ats_load_peers;
INSERT INTO users (id, organization_id, email, display_name, org_role, status, created_at)
SELECT owner_id, org, 'peer-' || n || '@volume.example.test', 'Peer owner', 'owner', 'active', seeded_at
FROM ats_load_peers;

INSERT INTO candidates (id, organization_id, business_unit_id, full_name, email, created_by,
                        last_activity_at, retention_until, created_at)
SELECT md5('peer-candidate:' || p.n || ':' || i)::uuid, p.org, p.unit, c.full_name,
       'peer-' || p.n || '-' || i || '@volume.example.test',
       jsonb_build_object('kind', 'user', 'id', p.owner_id), p.seeded_at,
       timestamptz '2028-01-01 00:00:00+00', p.seeded_at
FROM generate_series(0, 4999) AS i
JOIN candidates c ON c.id = md5('ats-load:candidate:0:' || i)::uuid
    AND c.organization_id = md5('ats-load:org')::uuid
CROSS JOIN ats_load_peers p;

DO $$
BEGIN
    IF (SELECT count(*) FROM (
        SELECT p.org FROM ats_load_peers p
        JOIN candidates c ON c.organization_id = p.org AND c.business_unit_id = p.unit
        GROUP BY p.org HAVING count(*) = 5000 AND bool_or(talvoro_search_fold(c.full_name) LIKE '%jose%')
    ) AS populated) <> 20 THEN
        RAISE EXCEPTION 'missing competing search tenants';
    END IF;
END $$;

-- The ranking state triggers plan their refresh, and the key check of its rows, with no statistics
-- while one transaction fills the tables, which takes hours at this size. The one on applications is
-- off for the bulk insert, and a refresh after ANALYZE writes every row, as the migration's backfill
-- does.
ALTER TABLE applications DISABLE TRIGGER applications_ranking_insert;

INSERT INTO applications (id, organization_id, business_unit_id, job_id, candidate_id, current_stage_id,
                          stage_entered_at, source, created_by, created_at, updated_at)
SELECT md5('ats-load:application:' || j || ':' || i)::uuid, md5('ats-load:org')::uuid,
       md5('ats-load:unit')::uuid, md5('ats-load:job:' || j)::uuid,
       md5('ats-load:candidate:' || j || ':' || i)::uuid,
       md5('ats-load:stage:' || j || ':' || stage_key)::uuid,
       timestamptz '2026-01-01 00:00:00+00' + entered_offset * interval '1 second', 'staff',
       jsonb_build_object('kind', 'user', 'id', md5('ats-load:user')::uuid),
       timestamptz '2026-01-01 00:00:00+00' + i * interval '1 second',
       timestamptz '2026-01-01 00:00:00+00' + i * interval '1 second'
FROM ats_load_rows;

ALTER TABLE applications ENABLE TRIGGER applications_ranking_insert;
ANALYZE candidates;
ANALYZE applications;
SELECT public.veytor_refresh_ranking_states(md5('ats-load:org')::uuid, array_agg(id))
FROM candidates WHERE organization_id = md5('ats-load:org')::uuid;

-- Panel rows on 10% of the cards (spec §7.9): every row with i % 10 = 3, in every job. Half are
-- requested (i % 20 = 3) and half submitted (i % 20 = 13). The panelist is the unit's one user, in
-- the card's current stage, so a card holds at most one row. Ties (i % 10 = 0) never carry one.
INSERT INTO scorecard_submissions (id, organization_id, business_unit_id, job_id, application_id,
                                   stage_id, interviewer_user_id, status, template_snapshot, ratings,
                                   recommendation, requested_by, requested_at, submitted_at)
SELECT md5('ats-load:scorecard:' || r.j || ':' || r.i)::uuid, a.organization_id, a.business_unit_id,
       a.job_id, a.id, a.current_stage_id, md5('ats-load:user')::uuid,
       CASE WHEN r.i % 20 = 3 THEN 'requested' ELSE 'submitted' END,
       CASE WHEN r.i % 20 = 13 THEN '[{"key":"skills","label":"Skills"}]'::jsonb END,
       CASE WHEN r.i % 20 = 13 THEN '[{"key":"skills","score":3}]'::jsonb END,
       CASE WHEN r.i % 20 = 13 THEN 'yes' END,
       jsonb_build_object('kind', 'user', 'id', md5('ats-load:user')::uuid),
       timestamptz '2026-01-01 00:00:00+00' + r.i * interval '1 second',
       CASE WHEN r.i % 20 = 13 THEN timestamptz '2026-01-01 00:00:00+00' + r.i * interval '1 second' END
FROM ats_load_rows r
JOIN applications a ON a.id = md5('ats-load:application:' || r.j || ':' || r.i)::uuid
WHERE r.i % 10 = 3;

-- The application counters (§5.2) equal a recount of those rows.
UPDATE applications a
SET scorecards_requested = c.requested, scorecards_submitted = c.submitted
FROM (
    SELECT application_id,
           count(*) FILTER (WHERE status = 'requested') AS requested,
           count(*) FILTER (WHERE status = 'submitted') AS submitted
    FROM scorecard_submissions GROUP BY application_id
) c
WHERE a.id = c.application_id;
DROP TABLE ats_load_rows;
