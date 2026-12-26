-- A deleted delivery takes its redeliveries with it. Without this index, each cascaded delete
-- scans all deliveries of the organization.
CREATE INDEX webhook_deliveries_redelivery_idx
    ON webhook_deliveries (organization_id, redelivery_of) WHERE redelivery_of IS NOT NULL;
