-- Workflow versions. A definition's name is its family; its rows are the
-- versions. One that has never been published (`published_at` NULL) is a
-- draft and can be edited; after that its steps never change. At most one
-- version is offered at a time (`is_published`), and publishing moves the
-- family's catalog items to it.
CREATE TABLE connectors (
    id             BINARY(16)   NOT NULL PRIMARY KEY,
    name           VARCHAR(100) NOT NULL,
    target_system  VARCHAR(16)  NOT NULL
                       CHECK (target_system IN ('jira', 'glpi', 'freshservice', 'webhook')),
    -- Address and credentials, encrypted (see server::connector_registry).
    config_enc     BLOB         NOT NULL,
    is_enabled     BOOLEAN      NOT NULL DEFAULT TRUE,
    created_at     TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3),

    CONSTRAINT uq_connectors_name UNIQUE (name)
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci;

ALTER TABLE workflow_definitions
    ADD COLUMN published_at  TIMESTAMP  NULL AFTER is_published,
    -- Counts saves of a draft, so two people can't overwrite each other.
    ADD COLUMN revision      INT        NOT NULL DEFAULT 0 AFTER published_at,
    -- Written by the starter catalog, which may then replace it.
    ADD COLUMN seeded        BOOLEAN    NOT NULL DEFAULT FALSE AFTER revision,
    -- NULL: the target system's default connection.
    ADD COLUMN connector_id  BINARY(16) NULL AFTER target_system,
    ADD CONSTRAINT fk_workflow_definitions_connector
        FOREIGN KEY (connector_id) REFERENCES connectors (id) ON DELETE RESTRICT;

ALTER TABLE tickets
    -- NULL: the connection from the environment.
    ADD COLUMN connector_id BINARY(16) NULL AFTER target_system,
    ADD CONSTRAINT fk_tickets_connector
        FOREIGN KEY (connector_id) REFERENCES connectors (id) ON DELETE RESTRICT;

-- Until now a service could use a workflow nobody had published.
UPDATE workflow_definitions SET is_published = TRUE
    WHERE id IN (SELECT workflow_definition_id FROM service_catalog_items);
UPDATE workflow_definitions SET published_at = created_at
    WHERE is_published = TRUE
       OR id IN (SELECT workflow_definition_id FROM workflow_instances);
UPDATE workflow_definitions w
    JOIN (SELECT name, MAX(version) AS latest FROM workflow_definitions
          WHERE is_published = TRUE GROUP BY name) f ON f.name = w.name
    SET w.is_published = FALSE
    WHERE w.version < f.latest
      AND w.id NOT IN (SELECT workflow_definition_id FROM service_catalog_items);
UPDATE workflow_definitions SET seeded = TRUE WHERE name LIKE '% (starter catalog)';

-- Who sees a service. Restricted with no audience left means admins and
-- agents only, so deleting a department never opens its services to all.
ALTER TABLE service_catalog_items
    ADD COLUMN is_restricted BOOLEAN NOT NULL DEFAULT FALSE AFTER is_active;

CREATE TABLE catalog_item_audience (
    id               BIGINT      NOT NULL AUTO_INCREMENT PRIMARY KEY,
    catalog_item_id  BINARY(16)  NOT NULL,
    department_id    BINARY(16)  NULL,
    role             VARCHAR(20) NULL,

    CONSTRAINT chk_audience_one CHECK ((department_id IS NULL) <> (role IS NULL)),
    CONSTRAINT fk_audience_item FOREIGN KEY (catalog_item_id)
        REFERENCES service_catalog_items (id) ON DELETE CASCADE,
    CONSTRAINT fk_audience_department FOREIGN KEY (department_id)
        REFERENCES departments (id) ON DELETE CASCADE
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci;
