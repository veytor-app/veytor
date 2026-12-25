-- The title of a job as it was last approved (resume matching spec §7.10). An open job is its
-- approved content; a job taken back to draft keeps the title here, so a candidate never reads a
-- draft one.

SELECT set_config('talvoro.system_access', 'on', true);

ALTER TABLE jobs ADD COLUMN approved_title text;

-- A closed job or a draft may hold an edit that was never approved, so neither is copied.
UPDATE jobs SET approved_title = title WHERE status IN ('open', 'filled');

CREATE FUNCTION talvoro_jobs_keep_approved_title() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    NEW.approved_title := NEW.title;
    RETURN NEW;
END $$;

CREATE TRIGGER jobs_keep_approved_title
    BEFORE INSERT OR UPDATE ON jobs
    FOR EACH ROW WHEN (NEW.status = 'open')
    EXECUTE FUNCTION talvoro_jobs_keep_approved_title();

SELECT set_config('talvoro.system_access', 'off', true);
