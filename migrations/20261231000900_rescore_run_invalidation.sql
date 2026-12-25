-- Re-score recovery (job calibration spec §6.7). A change that can make an application newly
-- outstanding reopens the settlement of its job's current run, in the changing transaction. The
-- database does it, so no writer can forget it. A write that only removes work (a new application
-- without a resume, a purge, an erasure, a failed parse) reopens nothing, so it resets no
-- counter. A parse also reopens the candidate's other jobs: their next pass settles them again.
-- The functions run as the invoker.

-- New evidence: the sweep settles the run again. The jobs are locked before their runs, the order
-- of a job transition: the changing transaction also takes `FOR KEY SHARE` on the jobs when it
-- writes their pipeline events. Jobs and runs are locked in job order.
CREATE FUNCTION public.veytor_invalidate_rescore_runs(organization uuid, job_ids uuid[])
    RETURNS void
    LANGUAGE sql SECURITY INVOKER SET search_path = pg_catalog, public
    AS $$
SELECT 1 FROM public.jobs
WHERE organization_id = organization AND id = ANY (job_ids)
ORDER BY id
FOR KEY SHARE;

WITH stale AS (
    SELECT r.job_id, r.calibration_version, r.match_settings_version
    FROM public.job_rescore_runs r
    JOIN public.jobs j ON j.organization_id = r.organization_id AND j.id = r.job_id
        AND j.match_settings_version = r.match_settings_version
    WHERE r.organization_id = organization AND r.job_id = ANY (job_ids)
        AND r.completed_at IS NOT NULL
    ORDER BY r.job_id
    FOR NO KEY UPDATE OF r
)
UPDATE public.job_rescore_runs r SET evidence_revision = r.evidence_revision + 1,
    pending_recovery_revision = NULL, outstanding_count = NULL, incomplete_at = NULL,
    incomplete_reason = NULL, unsettled_recovery_passes = 0
FROM stale
WHERE r.job_id = stale.job_id AND r.calibration_version = stale.calibration_version
    AND r.match_settings_version = stale.match_settings_version
$$;

CREATE FUNCTION public.veytor_invalidate_rescore_of_candidate() RETURNS trigger
    LANGUAGE plpgsql SECURITY INVOKER SET search_path = pg_catalog, public
    AS $$
DECLARE
    candidate uuid := CASE TG_TABLE_NAME WHEN 'candidates' THEN (to_jsonb(NEW) ->> 'id')::uuid
        ELSE (to_jsonb(NEW) ->> 'candidate_id')::uuid END;
BEGIN
    PERFORM public.veytor_invalidate_rescore_runs(NEW.organization_id, ARRAY(
        SELECT a.job_id FROM public.applications a
        WHERE a.organization_id = NEW.organization_id AND a.candidate_id = candidate));
    RETURN NULL;
END
$$;

-- Leaving `open` fences the running pass and keeps what was settled. Opening asks for a new
-- settlement. Committed charges, failed passes and a terminal reason stay (job calibration spec
-- §6.7, "Opening and reopening").
CREATE FUNCTION public.veytor_fence_rescore_on_job_change() RETURNS trigger
    LANGUAGE plpgsql SECURITY INVOKER SET search_path = pg_catalog, public
    AS $$
BEGIN
    IF OLD.requirements_json -> 'criteria' IS DISTINCT FROM NEW.requirements_json -> 'criteria'
    THEN
        PERFORM public.veytor_invalidate_rescore_runs(NEW.organization_id, ARRAY[NEW.id]);
    ELSIF OLD.status IS DISTINCT FROM NEW.status AND 'open' IN (OLD.status, NEW.status) THEN
        UPDATE public.job_rescore_runs SET evidence_revision = evidence_revision + 1,
            pending_recovery_revision = NULL,
            outstanding_count = CASE WHEN NEW.status = 'open' THEN NULL
                ELSE outstanding_count END
        WHERE organization_id = NEW.organization_id AND job_id = NEW.id
            AND match_settings_version = NEW.match_settings_version;
    END IF;
    RETURN NULL;
END
$$;

CREATE TRIGGER jobs_fence_rescore
    AFTER UPDATE OF status, requirements_json ON jobs
    FOR EACH ROW EXECUTE FUNCTION public.veytor_fence_rescore_on_job_change();

-- Each fires only when the new state can count. Every one locks all runs of the candidate in job
-- order in its first statement, so two candidates who share jobs cannot deadlock.
CREATE TRIGGER resume_parses_invalidate_rescore
    AFTER UPDATE OF status, consent_grant_id ON resume_parses
    FOR EACH ROW
    WHEN (NEW.status = 'succeeded'
        AND (OLD.status, OLD.consent_grant_id) IS DISTINCT FROM (NEW.status, NEW.consent_grant_id))
    EXECUTE FUNCTION public.veytor_invalidate_rescore_of_candidate();

CREATE TRIGGER candidate_documents_invalidate_rescore
    AFTER UPDATE OF review_status, application_id, candidate_id ON candidate_documents
    FOR EACH ROW
    WHEN (NEW.review_status = 'accepted'
        AND (OLD.review_status, OLD.application_id, OLD.candidate_id)
            IS DISTINCT FROM (NEW.review_status, NEW.application_id, NEW.candidate_id))
    EXECUTE FUNCTION public.veytor_invalidate_rescore_of_candidate();

CREATE TRIGGER application_submissions_invalidate_rescore
    AFTER UPDATE OF confirmed_at ON application_submissions
    FOR EACH ROW
    WHEN (NEW.confirmed_at IS NOT NULL AND OLD.confirmed_at IS DISTINCT FROM NEW.confirmed_at)
    EXECUTE FUNCTION public.veytor_invalidate_rescore_of_candidate();

CREATE TRIGGER candidates_invalidate_rescore
    AFTER UPDATE OF email, phone ON candidates
    FOR EACH ROW
    WHEN (NEW.anonymized_at IS NULL
        AND (OLD.email, OLD.phone) IS DISTINCT FROM (NEW.email, NEW.phone))
    EXECUTE FUNCTION public.veytor_invalidate_rescore_of_candidate();

CREATE TRIGGER applications_invalidate_rescore_on_resume
    AFTER UPDATE OF resume_document_id ON applications
    FOR EACH ROW
    WHEN (NEW.resume_document_id IS NOT NULL
        AND OLD.resume_document_id IS DISTINCT FROM NEW.resume_document_id)
    EXECUTE FUNCTION public.veytor_invalidate_rescore_of_candidate();
