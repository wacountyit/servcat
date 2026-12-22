-- Restricted services become visible to everyone again, and connections
-- set up in ServCat are lost: set them in the environment first.
DROP TABLE catalog_item_audience;
ALTER TABLE service_catalog_items DROP COLUMN is_restricted;

ALTER TABLE tickets
    DROP FOREIGN KEY fk_tickets_connector,
    DROP COLUMN connector_id;
ALTER TABLE workflow_definitions
    DROP FOREIGN KEY fk_workflow_definitions_connector,
    DROP COLUMN connector_id,
    DROP COLUMN seeded,
    DROP COLUMN revision,
    DROP COLUMN published_at;
DROP TABLE connectors;
