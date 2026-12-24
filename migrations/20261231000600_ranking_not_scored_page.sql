-- The job's applications by identifier: the `not_scored` page of the ranking and the fan-out of a
-- re-score walk them in this order.
CREATE INDEX applications_job_id_idx ON applications (organization_id, business_unit_id, job_id, id);
