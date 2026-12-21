-- Recent failed password sign-ins, counted per account, per address, and per
-- pair of the two (see server::login_limit). `id` is a keyed hash: people
-- type passwords into the email box, so what was typed isn't stored.
CREATE TABLE login_limits (
    id            CHAR(64)     NOT NULL PRIMARY KEY,
    failures      INT          NOT NULL DEFAULT 0,
    counting_from TIMESTAMP(6) NOT NULL,
    blocked_until TIMESTAMP(6) NULL,

    INDEX idx_login_limits_counting_from (counting_from)
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci;
