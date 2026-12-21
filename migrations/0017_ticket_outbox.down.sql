-- Without the worker nothing would ever send these, so they become failures.
UPDATE tickets SET dispatch_status = 'failed',
    last_error = COALESCE(last_error, 'Not sent: the dispatch worker was removed')
    WHERE dispatch_status = 'pending';
UPDATE workflow_instances SET status = 'failed', completed_at = CURRENT_TIMESTAMP
    WHERE status = 'submitting';
-- The old schema can't describe a ticket that was never prepared.
DELETE FROM tickets WHERE target_system IS NULL OR rendered_payload_json IS NULL;

DROP INDEX idx_tickets_due ON tickets;
ALTER TABLE tickets
    DROP COLUMN attempts,
    DROP COLUMN next_attempt_at,
    DROP COLUMN maybe_delivered,
    DROP COLUMN failure_notified_at,
    MODIFY COLUMN target_system VARCHAR(16) NOT NULL
        CHECK (target_system IN ('jira', 'glpi', 'freshservice', 'webhook')),
    MODIFY COLUMN rendered_payload_json JSON NOT NULL;

ALTER TABLE workflow_instances
    MODIFY COLUMN status VARCHAR(20) NOT NULL DEFAULT 'in_progress'
        CHECK (status IN
            ('in_progress', 'awaiting_approval', 'completed', 'rejected', 'cancelled', 'failed'));
