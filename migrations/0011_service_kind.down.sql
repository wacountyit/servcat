ALTER TABLE service_catalog_items DROP CONSTRAINT chk_catalog_items_kind;
ALTER TABLE service_catalog_items
    DROP COLUMN kind,
    DROP COLUMN seed_revision;
