DROP TABLE audit_chain;
ALTER TABLE audit_log
    DROP INDEX uq_audit_log_seq,
    DROP COLUMN hash,
    DROP COLUMN prev_hash,
    DROP COLUMN seq;
