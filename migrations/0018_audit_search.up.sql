-- Sub-second times, so entries written in the same second list in the order
-- they happened, and an index for filtering by action.
ALTER TABLE audit_log
    MODIFY COLUMN created_at TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6);

CREATE INDEX idx_audit_log_action ON audit_log (action, created_at);
