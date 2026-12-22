-- Sign-ins through Entra ID that are under way. In the database rather than
-- in memory so that a sign-in can start on one copy of the server and
-- finish on another.
CREATE TABLE sso_pending (
    -- SHA-256 of the `state` or one-time code the browser holds, so reading
    -- this table doesn't let anyone finish somebody else's sign-in.
    id             BINARY(32)   NOT NULL PRIMARY KEY,
    kind           VARCHAR(16)  NOT NULL CHECK (kind IN ('login', 'handoff')),
    -- For a login: what Entra ID's answer is checked against.
    pkce_verifier  VARCHAR(128) NULL,
    nonce          VARCHAR(64)  NULL,
    -- For a handoff: who signed in.
    user_id        BINARY(16)   NULL,
    expires_at     TIMESTAMP    NOT NULL,

    CONSTRAINT fk_sso_pending_user
        FOREIGN KEY (user_id) REFERENCES users (id) ON DELETE CASCADE
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci;

CREATE INDEX idx_sso_pending_expires ON sso_pending (expires_at);

-- The directory changes an admin was last shown and may now apply; at most
-- one row.
CREATE TABLE directory_preview (
    id         TINYINT    NOT NULL PRIMARY KEY CHECK (id = 1),
    plan_json  LONGTEXT   NOT NULL,
    created_at TIMESTAMP  NOT NULL DEFAULT CURRENT_TIMESTAMP
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci;
