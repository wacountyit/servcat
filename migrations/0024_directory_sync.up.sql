-- Roles, departments and managers from Microsoft Entra ID.
ALTER TABLE users
    ADD COLUMN job_title VARCHAR(255) NULL AFTER display_name,
    -- Deactivated by the sync, so the sync may also undo it.
    ADD COLUMN directory_deactivated BOOLEAN NOT NULL DEFAULT FALSE AFTER is_active;

-- Granted through a mapping, so signing in may also take it away.
ALTER TABLE user_roles
    ADD COLUMN from_directory BOOLEAN NOT NULL DEFAULT FALSE;

ALTER TABLE org_settings
    ADD COLUMN directory_sync BOOLEAN NOT NULL DEFAULT FALSE;

CREATE TABLE directory_role_mappings (
    -- An app role's value, or a group's object ID.
    claim_value  VARCHAR(255) NOT NULL,
    role_id      VARCHAR(32)  NOT NULL,
    description  VARCHAR(255) NULL,

    PRIMARY KEY (claim_value, role_id),
    CONSTRAINT fk_directory_role_mappings_role
        FOREIGN KEY (role_id) REFERENCES roles (id) ON DELETE CASCADE
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci;

-- Only for names that differ from the ServCat department's own.
CREATE TABLE directory_department_mappings (
    directory_name  VARCHAR(255) NOT NULL PRIMARY KEY,
    -- NULL: people in it are left without a department on purpose.
    department_id   BINARY(16)   NULL,

    CONSTRAINT fk_directory_department_mappings_department
        FOREIGN KEY (department_id) REFERENCES departments (id) ON DELETE CASCADE
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci;

CREATE TABLE directory_sync_runs (
    id           BINARY(16)   NOT NULL PRIMARY KEY,
    -- NULL: ran by itself.
    started_by   BINARY(16)   NULL,
    -- 'held': it would have deactivated too many people to do unasked.
    status       VARCHAR(16)  NOT NULL
                     CHECK (status IN ('applied', 'held', 'failed')),
    error        TEXT         NULL,
    plan_json    LONGTEXT     NULL,
    finished_at  TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),

    CONSTRAINT fk_directory_sync_runs_started_by
        FOREIGN KEY (started_by) REFERENCES users (id) ON DELETE SET NULL
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci;

CREATE INDEX idx_directory_sync_runs_finished_at ON directory_sync_runs (finished_at);
