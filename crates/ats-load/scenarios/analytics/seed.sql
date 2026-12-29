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

-- One application in ten has an offer on an opening of its own, approved and sent, in one of four
-- outcomes. The offers are written as erased rows, which hold no letter or signature.
CREATE TEMPORARY TABLE ats_load_offers AS
SELECT a.id AS application_id, a.organization_id, a.business_unit_id, a.job_id, a.candidate_id,
       a.created_by, a.created_at, (n / 10) % 4 AS outcome
FROM (
    SELECT *, row_number() OVER (ORDER BY id) AS n
    FROM applications WHERE organization_id = md5('ats-load:org')::uuid
) a
WHERE n % 10 = 0;

INSERT INTO job_openings (id, organization_id, business_unit_id, job_id, status, created_at)
SELECT md5('ats-load:offer-opening:' || application_id)::uuid, organization_id, business_unit_id,
       job_id, 'open', created_at
FROM ats_load_offers;

INSERT INTO job_offers (id, organization_id, business_unit_id, job_id, application_id,
                        candidate_id, job_opening_id, status, contract_type, created_by,
                        created_at, updated_at, erased_at, submitted_at, approved_at, sent_at,
                        expires_at, link_version, answered_at, answer_proof, decline_reason,
                        withdrawn_at, withdrawn_reason, base_salary_cents, currency,
                        salary_period, start_date, signed_disclosure_sha256,
                        signed_disclosure_pack, signed_disclosure_version)
SELECT md5('ats-load:offer:' || application_id)::uuid, organization_id, business_unit_id, job_id,
       application_id, candidate_id, md5('ats-load:offer-opening:' || application_id)::uuid,
       (ARRAY['accepted', 'declined', 'sent_to_candidate', 'withdrawn'])[outcome + 1],
       'permanent', created_by, created_at, created_at, created_at,
       created_at + interval '1 hour', created_at + interval '1 day', created_at + interval '2 days',
       created_at + interval '9 days', 1,
       CASE WHEN outcome < 2 THEN created_at + interval '3 days' END,
       CASE WHEN outcome < 2 THEN 'email_link' END,
       CASE WHEN outcome = 1 THEN 'compensation' END,
       CASE WHEN outcome = 3 THEN created_at + interval '3 days' END,
       CASE WHEN outcome = 3 THEN 'staff' END, 100, 'USD', 'year', date '2027-01-01',
       CASE WHEN outcome = 0 THEN decode(repeat('00', 32), 'hex') END,
       CASE WHEN outcome = 0 THEN 'us' END, CASE WHEN outcome = 0 THEN 1 END
FROM ats_load_offers;

INSERT INTO offer_approvals (id, organization_id, business_unit_id, offer_id, revision,
                             approver_user_id, erased_at, decision, decided_at)
SELECT md5('ats-load:offer-approval:' || application_id)::uuid, organization_id, business_unit_id,
       md5('ats-load:offer:' || application_id)::uuid, 1, md5('ats-load:user')::uuid, created_at,
       'approved', created_at + interval '1 day'
FROM ats_load_offers;

DROP TABLE ats_load_offers;

-- One application in ten booked one interview; one in four of those was cancelled. Each takes a
-- quarter hour of its own, so the one interviewer is never booked twice.
CREATE TEMPORARY TABLE ats_load_interviews AS
SELECT a.id AS application_id, a.organization_id, a.business_unit_id, a.job_id, a.candidate_id,
       a.current_stage_id, a.created_by, a.created_at, (n / 10) % 4 = 0 AS cancelled,
       timestamptz '2026-02-01 00:00:00+00' + (n / 10) * interval '15 minutes' AS starts_at
FROM (
    SELECT *, row_number() OVER (ORDER BY id) AS n
    FROM applications WHERE organization_id = md5('ats-load:org')::uuid
) a
WHERE n % 10 = 1;

INSERT INTO scheduling_links (id, organization_id, business_unit_id, job_id, application_id,
                              candidate_id, stage_id, interviewer_user_id, duration_minutes,
                              status, expires_at, invitation_channel, invitation_delivery,
                              created_by, created_at, updated_at)
SELECT md5('ats-load:link:' || application_id)::uuid, organization_id, business_unit_id, job_id,
       application_id, candidate_id, current_stage_id, md5('ats-load:user')::uuid, 15,
       'completed', created_at + interval '14 days', 'none', 'no_channel', created_by, created_at,
       created_at
FROM ats_load_interviews;

INSERT INTO scheduled_events (id, organization_id, business_unit_id, job_id, application_id,
                              link_id, candidate_id, interviewer_user_id, provider,
                              provider_account_id, starts_at, ends_at, blocked_range,
                              interviewer_time_zone, status, cancel_reason, cancelled_at,
                              calendar_sync, sync_operation, reminder_channel,
                              confirmation_delivery, booked_at)
SELECT md5('ats-load:event:' || application_id)::uuid, organization_id, business_unit_id, job_id,
       application_id, md5('ats-load:link:' || application_id)::uuid, candidate_id,
       md5('ats-load:user')::uuid, 'google', 'ats-load', starts_at,
       starts_at + interval '15 minutes', tstzrange(starts_at, starts_at + interval '15 minutes'),
       'UTC', CASE WHEN cancelled THEN 'cancelled' ELSE 'confirmed' END,
       CASE WHEN cancelled THEN 'candidate' END,
       CASE WHEN cancelled THEN created_at + interval '2 days' END, 'pending', 'create', 'none',
       'pending', created_at + interval '1 day'
FROM ats_load_interviews;

DROP TABLE ats_load_interviews;
