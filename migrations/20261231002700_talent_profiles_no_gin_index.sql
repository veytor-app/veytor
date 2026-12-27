-- Under forced row-level security PostgreSQL uses an index for a condition only when its operator
-- is leakproof. `@@` and `@>` are not, so no search could use these indexes, and every profile
-- write maintained both (ADR 0012 section 1).
DROP INDEX talent_profiles_search_idx;
DROP INDEX talent_profiles_skills_idx;
