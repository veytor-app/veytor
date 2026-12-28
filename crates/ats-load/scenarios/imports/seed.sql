-- The import scenario's dataset (ADR 0024, "Budgets"): an empty unit with one open job.

INSERT INTO organizations (id, slug, name, created_at)
VALUES (md5('ats-load:org')::uuid, 'ats-load-volume', 'Volume Run Organization', now());

INSERT INTO business_units (id, organization_id, name, country_code, currency_code, distance_unit, created_at)
VALUES (md5('ats-load:unit')::uuid, md5('ats-load:org')::uuid, 'Volume Run Unit', 'US', 'USD', 'mi', now());

INSERT INTO users (id, organization_id, email, display_name, org_role, status, created_at)
VALUES (md5('ats-load:user')::uuid, md5('ats-load:org')::uuid, 'owner@volume.example.test',
        'Volume Owner', 'owner', 'active', now());

INSERT INTO jobs (id, organization_id, business_unit_id, status, title, location_country_code,
                  currency, created_by, created_at, updated_at, opened_at)
VALUES (md5('ats-load:job:0')::uuid, md5('ats-load:org')::uuid, md5('ats-load:unit')::uuid, 'open',
        'Volume job', 'US', 'USD',
        jsonb_build_object('kind', 'user', 'id', md5('ats-load:user')::uuid), now(), now(), now());

INSERT INTO pipeline_stages (id, organization_id, business_unit_id, job_id, category, default_key,
                             position, created_at, updated_at)
SELECT md5('ats-load:stage:' || defaults.default_key)::uuid, md5('ats-load:org')::uuid,
       md5('ats-load:unit')::uuid, md5('ats-load:job:0')::uuid, defaults.category,
       defaults.default_key, defaults.position, now(), now()
FROM (VALUES
    ('active', 'applied', 'C'),
    ('active', 'screening', 'O'),
    ('active', 'interview', 'b'),
    ('active', 'offer', 'n'),
    ('hired', 'hired', 'x'),
    ('rejected', 'rejected', 'y')
) AS defaults (category, default_key, position);
