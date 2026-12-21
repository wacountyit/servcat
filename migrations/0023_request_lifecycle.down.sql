-- Comments, timelines and email preferences are lost. Requests with IT go
-- back to `completed`, which is what sending a ticket used to mean.
DROP TABLE notification_opt_outs;
DROP TABLE request_events;

UPDATE tickets
    SET dispatch_status = 'failed',
        failure_notified_at = CURRENT_TIMESTAMP,
        last_error = 'Withdrawn by the requester before it was sent.'
    WHERE dispatch_status = 'cancelled';
DROP INDEX idx_tickets_external_id ON tickets;
DROP INDEX idx_tickets_status_check ON tickets;
ALTER TABLE tickets
    DROP COLUMN status_error,
    DROP COLUMN status_failures,
    DROP COLUMN next_status_check_at,
    DROP COLUMN external_updated_at,
    DROP COLUMN external_status,
    DROP COLUMN progress,
    MODIFY COLUMN dispatch_status VARCHAR(16) NOT NULL DEFAULT 'pending'
        CHECK (dispatch_status IN ('pending', 'sent', 'failed', 'acked'));

UPDATE workflow_instances
    SET status = 'completed',
        completed_at = COALESCE(completed_at, updated_at),
        updated_at = updated_at
    WHERE status IN ('submitted', 'in_progress_it', 'resolved', 'closed');
DROP INDEX idx_instances_submitted_at ON workflow_instances;
ALTER TABLE workflow_instances
    DROP FOREIGN KEY fk_instances_info_requested_by,
    DROP COLUMN info_requested_by,
    DROP COLUMN info_requested_at,
    DROP COLUMN submitted_at,
    MODIFY COLUMN status VARCHAR(20) NOT NULL DEFAULT 'in_progress'
        CHECK (status IN
            ('in_progress', 'awaiting_approval', 'submitting', 'completed', 'rejected', 'cancelled', 'failed'));
