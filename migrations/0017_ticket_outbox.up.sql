-- Tickets become an outbox: a request's ticket is written as `pending` in
-- the same transaction that moves the request to `submitting`, and a
-- background worker (server::dispatch) delivers it, retrying as needed.
ALTER TABLE workflow_instances
    MODIFY COLUMN status VARCHAR(20) NOT NULL DEFAULT 'in_progress'
        CHECK (status IN
            ('in_progress', 'awaiting_approval', 'submitting', 'completed', 'rejected', 'cancelled', 'failed'));

ALTER TABLE tickets
    -- NULL when the ticket couldn't be prepared at all (no target system, or
    -- a field mapping that doesn't render); last_error says why.
    MODIFY COLUMN target_system VARCHAR(16) NULL
        CHECK (target_system IN ('jira', 'glpi', 'freshservice', 'webhook')),
    MODIFY COLUMN rendered_payload_json JSON NULL,
    ADD COLUMN attempts            INT       NOT NULL DEFAULT 0 AFTER dispatch_status,
    -- When a pending ticket is next due. While an attempt is running this is
    -- its lease: if the process dies mid-send, the ticket falls due again.
    ADD COLUMN next_attempt_at     TIMESTAMP NULL AFTER attempts,
    -- An attempt may have reached the target without us hearing back, so the
    -- target is searched for the ticket before it is sent again.
    ADD COLUMN maybe_delivered     BOOLEAN   NOT NULL DEFAULT FALSE AFTER next_attempt_at,
    -- When admins were emailed about this failure.
    ADD COLUMN failure_notified_at TIMESTAMP NULL AFTER last_error;

CREATE INDEX idx_tickets_due ON tickets (dispatch_status, next_attempt_at);

-- Failures from before this existed: shown on the Dispatch page, but not
-- worth an email now.
UPDATE tickets
    SET maybe_delivered = TRUE, failure_notified_at = CURRENT_TIMESTAMP
    WHERE dispatch_status = 'failed';

-- Tickets left `pending` by an interrupted dispatch were never retried and
-- nobody was told. They carry no reference to search the target for, so
-- they are handed to an admin rather than sent again automatically.
UPDATE workflow_instances i
    JOIN tickets t ON t.workflow_instance_id = i.id AND t.dispatch_status = 'pending'
    SET i.status = 'failed', i.completed_at = CURRENT_TIMESTAMP
    WHERE i.status IN ('in_progress', 'awaiting_approval');
UPDATE tickets
    SET dispatch_status = 'failed',
        maybe_delivered = TRUE,
        last_error = 'Interrupted while being sent, before automatic retries existed. Check the ticketing system before re-sending.'
    WHERE dispatch_status = 'pending';
