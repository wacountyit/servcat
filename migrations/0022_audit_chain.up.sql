-- Tamper evidence: entries are numbered, and each carries a keyed hash of its
-- contents and of the entry before it (see servcat_db's audit_chain). Entries
-- from before this are numbered and hashed by the server when it next starts.
ALTER TABLE audit_log
    ADD COLUMN seq BIGINT NULL,
    ADD COLUMN prev_hash CHAR(64) NULL,
    ADD COLUMN hash CHAR(64) NULL,
    ADD CONSTRAINT uq_audit_log_seq UNIQUE (seq);

-- The latest entry. Locked while adding one, so that they form one line.
CREATE TABLE audit_chain (
    id   TINYINT UNSIGNED NOT NULL PRIMARY KEY,
    seq  BIGINT           NOT NULL,
    hash CHAR(64)         NOT NULL,

    CONSTRAINT chk_audit_chain_singleton CHECK (id = 1)
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci;

INSERT INTO audit_chain (id, seq, hash) VALUES (1, 0, '');
