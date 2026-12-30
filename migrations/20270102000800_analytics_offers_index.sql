-- The offers whose outcome falls in a period, and the live offers whose expiry is derived, read
-- by the analytics dashboards (docs/adr/0021-recruiting-analytics-read-path-and-spam-clusters.md
-- A1). The interview tables need none: their indexes on main lead with organization and unit.
--
-- A plain CREATE INDEX blocks writes to job_offers while it builds. An installation with a large
-- table creates the same index CONCURRENTLY IF NOT EXISTS by hand first.
CREATE INDEX IF NOT EXISTS job_offers_analytics_idx
    ON job_offers (organization_id, business_unit_id, status, answered_at)
    INCLUDE (expires_at, sent_at);
