-- How long requests keep what people wrote in them. A finished request older
-- than its rule is cleared down to a stub: what was asked for, by whom, when,
-- how it ended and its ticket number.
CREATE TABLE retention_rules (
    -- A kind of service, or requests never submitted. No row: kept forever.
    applies_to   VARCHAR(20) NOT NULL PRIMARY KEY
                     CHECK (applies_to IN ('request', 'troubleshooting', 'urgent', 'unsubmitted')),
    keep_months  INT         NOT NULL CHECK (keep_months > 0)
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci;

ALTER TABLE workflow_instances
    -- When it was cleared down to a stub.
    ADD COLUMN purged_at    TIMESTAMP    NULL,
    -- Why it must be kept whatever the rules say, e.g. a legal hold.
    ADD COLUMN hold_reason  VARCHAR(500) NULL;

CREATE INDEX idx_instances_completed_at ON workflow_instances (completed_at);
