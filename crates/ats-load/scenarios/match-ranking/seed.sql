-- The match ranking scenario's reference dataset (docs/specs/resume-parsing-matching-and-explainability.md
-- §6.8): two large jobs of 120,000 applications. The first holds 100,000 current evaluations,
-- 10,000 pending and 10,000 not scored applications; every application of the second is scored.
-- Every value derives from the row index, so every run seeds the same rows. `:config_digest` and
-- `:criteria_digest` are filled in by the runner from the product's own functions, and
-- `ats_load_addresses` holds the address digest of each row under the run's key.
--
-- Row index i: below 120,000 the first job, where i % 12 = 10 is pending (consented, a resume, no
-- parse) and i % 12 = 11 is not scored (no consent); from 120,000 the second job. i % 4 = 1 is a
-- Fast Apply resume, i % 4 = 2 an inbound email resume, and the others are staff uploads.

INSERT INTO organizations (id, slug, name, created_at)
VALUES (md5('ats-load:org')::uuid, 'ats-load-volume', 'Volume Run Organization', timestamptz '2026-01-01 00:00:00+00');

INSERT INTO business_units (id, organization_id, name, country_code, currency_code, distance_unit, created_at)
VALUES (md5('ats-load:unit')::uuid, md5('ats-load:org')::uuid, 'Volume Run Unit', 'US', 'USD', 'mi',
        timestamptz '2026-01-01 00:00:00+00');

INSERT INTO users (id, organization_id, email, display_name, org_role, status, created_at)
VALUES (md5('ats-load:user')::uuid, md5('ats-load:org')::uuid, 'owner@volume.example.test',
        'Volume Owner', 'owner', 'active', timestamptz '2026-01-01 00:00:00+00');

INSERT INTO jobs (id, organization_id, business_unit_id, status, title, location_country_code,
                  currency, requirements_json, created_by, created_at, updated_at, opened_at)
VALUES (md5('ats-load:job')::uuid, md5('ats-load:org')::uuid, md5('ats-load:unit')::uuid, 'open',
        'Volume large job', 'US', 'USD',
        jsonb_build_object('criteria', jsonb_build_array(jsonb_build_object(
            'id', '00000000-0000-0000-0000-000000000001', 'name', 'Rust', 'weight', 100))),
        jsonb_build_object('kind', 'user', 'id', md5('ats-load:user')::uuid),
        timestamptz '2026-01-01 00:00:00+00', timestamptz '2026-01-01 00:00:00+00',
        timestamptz '2026-01-01 00:00:00+00');

INSERT INTO jobs (id, organization_id, business_unit_id, status, title, location_country_code,
                  currency, requirements_json, created_by, created_at, updated_at, opened_at)
SELECT md5('ats-load:scored-job')::uuid, organization_id, business_unit_id, status,
       'Volume scored job', location_country_code, currency, requirements_json, created_by,
       created_at, updated_at, opened_at
FROM jobs WHERE id = md5('ats-load:job')::uuid;

INSERT INTO pipeline_stages (id, organization_id, business_unit_id, job_id, category, default_key,
                             position, created_at, updated_at)
SELECT md5('ats-load:stage:' || job || ':' || default_key)::uuid, md5('ats-load:org')::uuid,
       md5('ats-load:unit')::uuid, md5('ats-load:' || job)::uuid, category, default_key, position,
       timestamptz '2026-01-01 00:00:00+00', timestamptz '2026-01-01 00:00:00+00'
FROM (VALUES ('active', 'applied', 'C'), ('active', 'screening', 'O'), ('active', 'interview', 'b'),
             ('active', 'offer', 'n'), ('hired', 'hired', 'x'), ('rejected', 'rejected', 'y'))
    AS defaults (category, default_key, position)
CROSS JOIN (VALUES ('job'), ('scored-job')) AS jobs (job);

INSERT INTO job_criterion_embeddings (organization_id, business_unit_id, job_id, criterion_id,
                                      text_digest, provider, model, dimensions, config_digest, embedding)
SELECT md5('ats-load:org')::uuid, md5('ats-load:unit')::uuid, md5('ats-load:' || job)::uuid,
       '00000000-0000-0000-0000-000000000001', sha256('Rust'), 'fake', 'fake-embed', 8,
       ':config_digest', '[1,0,0,0,0,0,0,0]'
FROM (VALUES ('job'), ('scored-job')) AS jobs (job);

CREATE TEMPORARY TABLE ats_load_rows AS
SELECT i, CASE WHEN i < 120000 THEN 'job' ELSE 'scored-job' END AS job,
       i >= 120000 OR i % 12 <> 11 AS consented, i >= 120000 OR i % 12 < 10 AS scored,
       CASE i % 4 WHEN 1 THEN 'fast_apply' WHEN 2 THEN 'inbound_email' ELSE 'staff_upload' END AS channel,
       md5('ats-load:candidate:' || i)::uuid AS candidate,
       md5('ats-load:application:' || i)::uuid AS application,
       md5('ats-load:consent:' || i)::uuid AS consent,
       md5('ats-load:document:' || i)::uuid AS document,
       md5('ats-load:parse:' || i)::uuid AS parse,
       timestamptz '2026-01-01 00:00:00+00' + i * interval '1 second' AS at
FROM generate_series(0, 239999) AS i;

-- The ranking state triggers plan their refresh with no statistics while one transaction fills the
-- tables, which takes hours at this size. They are off for the bulk inserts, and one refresh after
-- them writes every row, as the migration's backfill does. The run then compares the rows with
-- the full rule.
-- The key checks plan the same way, so each table is analyzed before the rows that refer to it.
ALTER TABLE applications DISABLE TRIGGER applications_ranking_insert;
ALTER TABLE privacy_consents DISABLE TRIGGER privacy_consents_ranking_insert;
ALTER TABLE candidate_documents DISABLE TRIGGER candidate_documents_ranking_insert;
ALTER TABLE application_submissions DISABLE TRIGGER application_submissions_ranking_insert;
ALTER TABLE resume_parses DISABLE TRIGGER resume_parses_ranking_insert;
ALTER TABLE application_fit_evaluations DISABLE TRIGGER application_fit_evaluations_ranking_insert;

INSERT INTO candidates (id, organization_id, business_unit_id, full_name, email, created_by,
                        last_activity_at, retention_until, created_at)
SELECT candidate, md5('ats-load:org')::uuid, md5('ats-load:unit')::uuid, 'Candidate ' || i,
       'candidate-' || i || '@volume.example.test',
       jsonb_build_object('kind', 'user', 'id', md5('ats-load:user')::uuid),
       at, timestamptz '2028-01-01 00:00:00+00', at
FROM ats_load_rows;
ANALYZE candidates;

INSERT INTO applications (id, organization_id, business_unit_id, job_id, candidate_id, current_stage_id,
                          stage_entered_at, source, created_by, created_at, updated_at)
SELECT application, md5('ats-load:org')::uuid, md5('ats-load:unit')::uuid, md5('ats-load:' || job)::uuid,
       candidate, md5('ats-load:stage:' || job || ':screening')::uuid, at, 'staff',
       jsonb_build_object('kind', 'user', 'id', md5('ats-load:user')::uuid), at, at
FROM ats_load_rows;
ANALYZE applications;

INSERT INTO privacy_consents (id, organization_id, business_unit_id, candidate_id, purpose, action,
                              notice_pack_id, notice_version, notice_sha256, locale, source,
                              occurred_at)
SELECT consent, md5('ats-load:org')::uuid, md5('ats-load:unit')::uuid, candidate, 'ai_scoring',
       'granted', 'us', 1, repeat('a', 64), 'en-US', 'portal', at
FROM ats_load_rows WHERE consented;
ANALYZE privacy_consents;

-- As the intakes write them: the address was checked when the document arrived.
INSERT INTO candidate_documents (id, organization_id, business_unit_id, candidate_id, application_id,
                                 kind, object_key, content_kind, size_bytes, sha256, created_at,
                                 channel, review_status, sender_key_digest, under_previous_address)
SELECT document, md5('ats-load:org')::uuid, md5('ats-load:unit')::uuid, candidate, application,
       'resume', 'volume/' || document, 'pdf', 10, encode(sha256(convert_to(document::text, 'UTF8')), 'hex'),
       at, channel, 'accepted', CASE WHEN channel = 'inbound_email' THEN digest END,
       CASE WHEN channel <> 'staff_upload' THEN false END
FROM ats_load_rows JOIN ats_load_addresses USING (i);
ANALYZE candidate_documents;

INSERT INTO application_submissions (id, organization_id, business_unit_id, job_id, candidate_id,
    application_id, document_id, kind, reference, contact_key_kind, contact_key_digest,
    submitted_contact, upload, knockout_answers, knockout_flagged, privacy_notice, form_revision,
    source, pending_consents, confirmed_at, confirmed_via, created_at)
SELECT md5('ats-load:submission:' || i)::uuid, md5('ats-load:org')::uuid, md5('ats-load:unit')::uuid,
       md5('ats-load:' || job)::uuid, candidate, application, document, 'initial',
       lpad(i::text, 8, '0'), 'email', digest, '{}'::jsonb, '{}'::jsonb, '[]'::jsonb, false,
       '{}'::jsonb, '1', 'career_site', '[]'::jsonb, at, 'email_link', at
FROM ats_load_rows JOIN ats_load_addresses USING (i)
WHERE channel = 'fast_apply';
ANALYZE application_submissions;

INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id, document_id, status,
                           extractor, parser_version, source_text, source_text_sha256,
                           parsed_profile_json, consent_grant_id, received_on, created_at, completed_at)
SELECT parse, md5('ats-load:org')::uuid, md5('ats-load:unit')::uuid, candidate, document, 'succeeded',
       'pdf_text', 'rp1', 'text', sha256(convert_to('text', 'UTF8')),
       '{"version":1,"positions":[],"skills":[],"languages":[]}'::jsonb, consent, date '2026-01-01', at, at
FROM ats_load_rows WHERE scored;
ANALYZE resume_parses;

INSERT INTO application_fit_evaluations (id, organization_id, business_unit_id, application_id,
    application_created_at, candidate_id, job_id, resume_parse_id, settings, settings_version,
    criteria_digest, consent_grant_id, config_digest, overall_skill_sim, recent_skill_sim,
    seniority_fit, fit_raw, score_halves, score_100, tier, criteria_details, ai_audit_entry_id,
    revision, evaluated_at)
SELECT md5('ats-load:evaluation:' || i)::uuid, md5('ats-load:org')::uuid, md5('ats-load:unit')::uuid,
       application, at, candidate, md5('ats-load:' || job)::uuid, parse, '{}'::jsonb, 1,
       decode(':criteria_digest', 'hex'), consent, ':config_digest', overall, recent, NULL, fit,
       halves, halves * 10,
       CASE WHEN halves >= 8 THEN 'high' WHEN halves >= 5 THEN 'medium' ELSE 'low' END,
       '[]'::jsonb, md5('ats-load:audit:' || i)::uuid, 1, at
FROM (
    SELECT r.*, (i * 7919) % 1001 AS overall, ((i::bigint * 104729) % 1001)::int AS recent,
           ((i * 7919) % 1001 + ((i::bigint * 104729) % 1001)::int) / 2 AS fit,
           ((((i * 7919) % 1001 + ((i::bigint * 104729) % 1001)::int) / 2) * 20 + 1000) / 2000 AS halves
    FROM ats_load_rows r WHERE r.scored
) AS scored;
ANALYZE application_fit_evaluations;

ALTER TABLE applications ENABLE TRIGGER applications_ranking_insert;
ALTER TABLE privacy_consents ENABLE TRIGGER privacy_consents_ranking_insert;
ALTER TABLE candidate_documents ENABLE TRIGGER candidate_documents_ranking_insert;
ALTER TABLE application_submissions ENABLE TRIGGER application_submissions_ranking_insert;
ALTER TABLE resume_parses ENABLE TRIGGER resume_parses_ranking_insert;
ALTER TABLE application_fit_evaluations ENABLE TRIGGER application_fit_evaluations_ranking_insert;
SELECT public.veytor_refresh_ranking_states(md5('ats-load:org')::uuid, array_agg(id))
FROM candidates WHERE organization_id = md5('ats-load:org')::uuid;

DROP TABLE ats_load_rows;
DROP TABLE ats_load_addresses;
