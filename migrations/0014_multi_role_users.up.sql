-- Replaces the single users.role column with a many-to-many user_roles
-- table: a user's permissions are the union of every role they hold, and
-- every user implicitly holds `requester` (it's never stored). `roles` is
-- the catalog of valid role ids, so a typo'd grant fails its foreign key
-- rather than silently granting nothing.
CREATE TABLE roles (
    id          VARCHAR(32)  NOT NULL PRIMARY KEY,
    label       VARCHAR(100) NOT NULL,
    created_at  TIMESTAMP    NOT NULL DEFAULT CURRENT_TIMESTAMP
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci;

INSERT INTO roles (id, label) VALUES
    ('requester', 'Requester'),
    ('approver', 'Approver'),
    ('agent', 'Agent'),
    ('admin', 'Admin'),
    ('department_head', 'Department head');

CREATE TABLE user_roles (
    user_id      BINARY(16)  NOT NULL,
    role_id      VARCHAR(32) NOT NULL,
    granted_by   BINARY(16)  NULL,
    granted_at   TIMESTAMP   NOT NULL DEFAULT CURRENT_TIMESTAMP,

    PRIMARY KEY (user_id, role_id),
    CONSTRAINT fk_user_roles_user
        FOREIGN KEY (user_id) REFERENCES users (id)
        ON DELETE CASCADE,
    CONSTRAINT fk_user_roles_role
        FOREIGN KEY (role_id) REFERENCES roles (id)
        ON DELETE RESTRICT,
    CONSTRAINT fk_user_roles_granted_by
        FOREIGN KEY (granted_by) REFERENCES users (id)
        ON DELETE SET NULL
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci;

CREATE INDEX idx_user_roles_role ON user_roles (role_id);

-- Every existing user keeps exactly the role they had.
INSERT INTO user_roles (user_id, role_id)
    SELECT id, role FROM users WHERE role <> 'requester';

-- The column's inline CHECK goes with it (MariaDB ties a column-level
-- constraint to the column definition; it can't be dropped on its own).
DROP INDEX idx_users_role ON users;
ALTER TABLE users DROP COLUMN role;
