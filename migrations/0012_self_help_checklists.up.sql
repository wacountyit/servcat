-- Self-help gate for `troubleshooting` catalog items: a checklist of basic
-- fixes a requester must attest to (or an admin-defined bypass reason they
-- must pick) before a request can be started. Enforced server-side in
-- server::orchestrator::start_instance, never only by the UI.
--
-- One checklist per service. `version` is bumped on every edit to its items
-- so an attestation can be tied to the exact list the requester saw; a
-- submission carrying a stale version is rejected.
CREATE TABLE service_checklist (
    id           BINARY(16)   NOT NULL PRIMARY KEY,
    service_id   BINARY(16)   NOT NULL,
    version      INT          NOT NULL DEFAULT 1,
    intro_text   TEXT         NULL,
    active       BOOLEAN      NOT NULL DEFAULT TRUE,
    created_at   TIMESTAMP    NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at   TIMESTAMP    NOT NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP,

    CONSTRAINT uq_service_checklist_service UNIQUE (service_id),
    CONSTRAINT fk_service_checklist_service
        FOREIGN KEY (service_id) REFERENCES service_catalog_items (id)
        ON DELETE CASCADE
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci;

-- `help_text` is a small Markdown subset (see server::web::markdown),
-- rendered as a collapsible "How?" under the item.
CREATE TABLE service_checklist_item (
    id             BINARY(16)   NOT NULL PRIMARY KEY,
    checklist_id   BINARY(16)   NOT NULL,
    position       INT          NOT NULL,
    label          VARCHAR(500) NOT NULL,
    help_text      TEXT         NULL,
    required       BOOLEAN      NOT NULL DEFAULT TRUE,
    created_at     TIMESTAMP    NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at     TIMESTAMP    NOT NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP,

    CONSTRAINT fk_checklist_item_checklist
        FOREIGN KEY (checklist_id) REFERENCES service_checklist (id)
        ON DELETE CASCADE
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci;

CREATE INDEX idx_checklist_item_checklist_position ON service_checklist_item (checklist_id, position);

-- An admin-defined way past the gate for when the standard fixes can't
-- apply (e.g. "I lost my phone"). `reason_code` is what an attestation
-- carries and what the ticket body reports.
CREATE TABLE service_checklist_bypass (
    id             BINARY(16)   NOT NULL PRIMARY KEY,
    checklist_id   BINARY(16)   NOT NULL,
    label          VARCHAR(255) NOT NULL,
    reason_code    VARCHAR(64)  NOT NULL,
    created_at     TIMESTAMP    NOT NULL DEFAULT CURRENT_TIMESTAMP,

    CONSTRAINT uq_checklist_bypass_code UNIQUE (checklist_id, reason_code),
    CONSTRAINT fk_checklist_bypass_checklist
        FOREIGN KEY (checklist_id) REFERENCES service_checklist (id)
        ON DELETE CASCADE
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci;

-- Append-only, feeds the per-service deflection report. Never updated or
-- deleted by the application.
CREATE TABLE checklist_event (
    id                  BINARY(16)  NOT NULL PRIMARY KEY,
    service_id          BINARY(16)  NOT NULL,
    user_id             BINARY(16)  NOT NULL,
    checklist_version   INT         NOT NULL,
    event               VARCHAR(16) NOT NULL
                            CHECK (event IN ('viewed', 'completed', 'submitted', 'bypassed')),
    created_at          TIMESTAMP   NOT NULL DEFAULT CURRENT_TIMESTAMP,

    CONSTRAINT fk_checklist_event_service
        FOREIGN KEY (service_id) REFERENCES service_catalog_items (id)
        ON DELETE CASCADE,
    CONSTRAINT fk_checklist_event_user
        FOREIGN KEY (user_id) REFERENCES users (id)
        ON DELETE CASCADE
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci;

CREATE INDEX idx_checklist_event_service_event ON checklist_event (service_id, event, created_at);

-- A requester's in-progress checked state, so a refresh (or a no-JS
-- "Confirm steps" round trip) doesn't wipe it. Keyed per user and
-- checklist; a draft whose version no longer matches is ignored.
CREATE TABLE checklist_draft (
    user_id                 BINARY(16) NOT NULL,
    checklist_id            BINARY(16) NOT NULL,
    checklist_version       INT        NOT NULL,
    checked_item_ids_json   JSON       NOT NULL,
    updated_at              TIMESTAMP  NOT NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP,

    PRIMARY KEY (user_id, checklist_id),
    CONSTRAINT fk_checklist_draft_user
        FOREIGN KEY (user_id) REFERENCES users (id)
        ON DELETE CASCADE,
    CONSTRAINT fk_checklist_draft_checklist
        FOREIGN KEY (checklist_id) REFERENCES service_checklist (id)
        ON DELETE CASCADE
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci;

-- Snapshot of the attestation accepted when the instance was started (item
-- labels and checked state, or the bypass used), so the outbound ticket
-- reports exactly what the requester saw even if the checklist is edited
-- before the ticket is dispatched.
ALTER TABLE workflow_instances ADD COLUMN self_help_json JSON NULL AFTER answers_json;
