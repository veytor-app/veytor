-- Talent pool intake without a job (career-builder-v2 §5.4). A submission with no job is one for
-- the talent pool: it is confirmed like an application, but it makes no application.

ALTER TABLE application_submissions
    ALTER COLUMN job_id DROP NOT NULL,
    -- The unnamed check that a confirmation sets all of its columns together.
    DROP CONSTRAINT application_submissions_check3,
    -- A confirmation sets all of these together; before it, the submission has no candidate.
    ADD CONSTRAINT application_submissions_confirmation_complete
        CHECK (num_nulls(confirmed_at, confirmed_via, candidate_id, document_id) IN (0, 4)),
    -- The kind and the application go with them for a job, and never without one.
    ADD CONSTRAINT application_submissions_application_of_job
        CHECK (CASE WHEN job_id IS NULL
                    THEN num_nonnulls(kind, application_id) = 0
                    ELSE num_nulls(confirmed_at, kind, application_id) IN (0, 3)
               END),
    -- What only an application carries, and the one key that always records the consent.
    ADD CONSTRAINT application_submissions_talent_pool_shape
        CHECK (job_id IS NOT NULL
               OR (contact_key_kind = 'email'
                   AND source = 'career_site'
                   AND source_detail IS NULL
                   AND referral_link_id IS NULL
                   AND tax_id_kind IS NULL
                   AND knockout_answers = '[]'
                   AND NOT knockout_flagged));
