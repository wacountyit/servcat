-- `kind` decides whether requesting a catalog item is gated by a self-help
-- checklist (`troubleshooting`), never gated because a delay could cause
-- harm (`urgent`), or a normal request (`request`). See
-- servcat_model::ServiceKind.
--
-- `seed_revision` records which revision of the starter-catalog seed last
-- touched this row (0 = created by hand, or by a seed that predates this
-- column). The seeder applies each revision's upgrades to an item at most
-- once, so an admin who later changes e.g. `kind` back is not overridden on
-- the next "Load starter catalog".
--
-- This and every later migration is reversible (`.up.sql`/`.down.sql`) so
-- `sqlx migrate revert` can back it out; 0001-0010 predate that and stay
-- simple, irreversible migrations.
ALTER TABLE service_catalog_items
    ADD COLUMN kind           VARCHAR(20) NOT NULL DEFAULT 'request' AFTER category,
    ADD COLUMN seed_revision  INT         NOT NULL DEFAULT 0 AFTER slug,
    ADD CONSTRAINT chk_catalog_items_kind CHECK (kind IN ('request', 'troubleshooting', 'urgent'));
