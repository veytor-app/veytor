-- Must be the first statement. The backfill has to see every move that committed while CREATE
-- TRIGGER waited for its lock, also where the role or database defaults to REPEATABLE READ,
-- which would keep the snapshot taken before the wait.
SET TRANSACTION ISOLATION LEVEL READ COMMITTED;

-- Stored stage counts for the pipeline board (ADR 0008 §6, pipeline-and-scorecards §5.2).
-- Each change of a count is a row of its own, so no move waits for another; a job of
-- ats-workers folds the rows of a job into one per stage. The sum of a stage's rows equals the
-- number of its applications in every snapshot.

CREATE TABLE pipeline_stage_count_entries (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    organization_id uuid NOT NULL,
    business_unit_id uuid NOT NULL,
    job_id uuid NOT NULL,
    -- Copied from applications.current_stage_id, which has the foreign key to the stage. None
    -- here: a fold must not wait for an archive.
    stage_id uuid NOT NULL,
    delta bigint NOT NULL CHECK (delta <> 0),
    folded boolean NOT NULL DEFAULT false,
    FOREIGN KEY (organization_id, business_unit_id, job_id)
        REFERENCES jobs (organization_id, business_unit_id, id)
) WITH (
    autovacuum_vacuum_scale_factor = 0.01,
    autovacuum_vacuum_insert_scale_factor = 0.01,
    autovacuum_analyze_scale_factor = 0.01
);

-- The board's read.
CREATE INDEX pipeline_stage_count_entries_read_idx
    ON pipeline_stage_count_entries (organization_id, business_unit_id, job_id, stage_id)
    INCLUDE (delta);
-- The fold's search for jobs with new rows.
CREATE INDEX pipeline_stage_count_entries_fold_idx
    ON pipeline_stage_count_entries (job_id) WHERE NOT folded;

ALTER TABLE pipeline_stage_count_entries ENABLE ROW LEVEL SECURITY;
ALTER TABLE pipeline_stage_count_entries FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON pipeline_stage_count_entries
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));

-- The database writes the change in the statement's own transaction, so no writer can forget
-- it. The functions run as the invoker: the rows pass the policy of the changing transaction.
CREATE FUNCTION public.veytor_count_inserted_applications() RETURNS trigger
    LANGUAGE plpgsql SECURITY INVOKER SET search_path = pg_catalog, public
    AS $$
BEGIN
    INSERT INTO public.pipeline_stage_count_entries
        (organization_id, business_unit_id, job_id, stage_id, delta)
    SELECT organization_id, business_unit_id, job_id, current_stage_id, count(*)
    FROM new_rows
    GROUP BY organization_id, business_unit_id, job_id, current_stage_id;
    RETURN NULL;
END
$$;

-- Transition tables rule out a column list, so this runs on every update and writes nothing
-- when the statement changed no stage.
CREATE FUNCTION public.veytor_count_updated_applications() RETURNS trigger
    LANGUAGE plpgsql SECURITY INVOKER SET search_path = pg_catalog, public
    AS $$
BEGIN
    INSERT INTO public.pipeline_stage_count_entries
        (organization_id, business_unit_id, job_id, stage_id, delta)
    SELECT organization_id, business_unit_id, job_id, current_stage_id, sum(change)
    FROM (
        SELECT organization_id, business_unit_id, job_id, current_stage_id, 1 AS change
        FROM new_rows
        UNION ALL
        SELECT organization_id, business_unit_id, job_id, current_stage_id, -1
        FROM old_rows
    ) changes
    GROUP BY organization_id, business_unit_id, job_id, current_stage_id
    HAVING sum(change) <> 0;
    RETURN NULL;
END
$$;

CREATE FUNCTION public.veytor_count_deleted_applications() RETURNS trigger
    LANGUAGE plpgsql SECURITY INVOKER SET search_path = pg_catalog, public
    AS $$
BEGIN
    INSERT INTO public.pipeline_stage_count_entries
        (organization_id, business_unit_id, job_id, stage_id, delta)
    SELECT organization_id, business_unit_id, job_id, current_stage_id, -count(*)
    FROM old_rows
    GROUP BY organization_id, business_unit_id, job_id, current_stage_id;
    RETURN NULL;
END
$$;

-- The triggers come before the backfill: creating them blocks writers of applications until
-- this migration commits, so no change is missed or counted twice.
CREATE TRIGGER applications_count_insert
    AFTER INSERT ON applications
    REFERENCING NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION public.veytor_count_inserted_applications();
CREATE TRIGGER applications_count_update
    AFTER UPDATE ON applications
    REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION public.veytor_count_updated_applications();
CREATE TRIGGER applications_count_delete
    AFTER DELETE ON applications
    REFERENCING OLD TABLE AS old_rows
    FOR EACH STATEMENT EXECUTE FUNCTION public.veytor_count_deleted_applications();

-- Both the source and target force RLS. System scope lasts only for the migration transaction.
SELECT set_config('talvoro.system_access', 'on', true);

INSERT INTO pipeline_stage_count_entries
    (organization_id, business_unit_id, job_id, stage_id, delta, folded)
SELECT organization_id, business_unit_id, job_id, current_stage_id, count(*), true
FROM applications
GROUP BY organization_id, business_unit_id, job_id, current_stage_id;
