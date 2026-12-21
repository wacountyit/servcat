-- What happens to a request after it's submitted: its ticket's status in the
-- ticketing system, withdrawing it, a conversation, and emails about it.
ALTER TABLE workflow_instances
    -- `completed` now only ends requests whose ticket can't be followed.
    MODIFY COLUMN status VARCHAR(20) NOT NULL DEFAULT 'in_progress'
        CHECK (status IN
            ('in_progress', 'awaiting_approval', 'submitting', 'submitted', 'in_progress_it',
             'resolved', 'closed', 'completed', 'rejected', 'cancelled', 'failed')),
    -- NULL while it's still being filled in.
    ADD COLUMN submitted_at      TIMESTAMP  NULL AFTER created_at,
    -- An approver is waiting for the requester to answer a question; the
    -- current approval step's reminder and expiry are on hold until then.
    ADD COLUMN info_requested_at TIMESTAMP  NULL,
    ADD COLUMN info_requested_by BINARY(16) NULL,
    ADD CONSTRAINT fk_instances_info_requested_by
        FOREIGN KEY (info_requested_by) REFERENCES users (id) ON DELETE SET NULL;

CREATE INDEX idx_instances_submitted_at ON workflow_instances (submitted_at);

UPDATE workflow_instances
    SET submitted_at = created_at, updated_at = updated_at
    WHERE status <> 'in_progress'
       OR EXISTS (SELECT 1 FROM tickets t WHERE t.workflow_instance_id = workflow_instances.id);

ALTER TABLE tickets
    MODIFY COLUMN dispatch_status VARCHAR(16) NOT NULL DEFAULT 'pending'
        CHECK (dispatch_status IN ('pending', 'sent', 'failed', 'acked', 'cancelled')),
    -- The last status seen in the target: what it amounts to, and what it's
    -- called there. NULL until first seen.
    ADD COLUMN progress             VARCHAR(16)  NULL
        CHECK (progress IN ('submitted', 'in_progress_it', 'resolved', 'closed')),
    ADD COLUMN external_status      VARCHAR(100) NULL,
    ADD COLUMN external_updated_at  TIMESTAMP(3) NULL,
    -- When to ask the target again; NULL when there's nothing to ask.
    ADD COLUMN next_status_check_at TIMESTAMP    NULL,
    ADD COLUMN status_failures      INT          NOT NULL DEFAULT 0,
    ADD COLUMN status_error         TEXT         NULL;

CREATE INDEX idx_tickets_status_check ON tickets (next_status_check_at);
CREATE INDEX idx_tickets_external_id ON tickets (external_ticket_id);

-- A request's timeline: things that happened to it, and what people wrote.
CREATE TABLE request_events (
    id                    BIGINT       NOT NULL AUTO_INCREMENT PRIMARY KEY,
    workflow_instance_id  BINARY(16)   NOT NULL,
    kind                  VARCHAR(32)  NOT NULL,
    -- NULL for the ticketing system, or ServCat itself.
    actor_user_id         BINARY(16)   NULL,
    detail                VARCHAR(500) NULL,
    -- Something a person wrote.
    body                  TEXT         NULL,
    created_at            TIMESTAMP    NOT NULL DEFAULT CURRENT_TIMESTAMP,
    email_pending         BOOLEAN      NOT NULL DEFAULT FALSE,
    -- Set when this should also be added to the ticket as a comment.
    push_status           VARCHAR(16)  NULL
                              CHECK (push_status IN ('pending', 'sent', 'failed')),
    push_attempts         INT          NOT NULL DEFAULT 0,
    next_push_at          TIMESTAMP    NULL,
    push_error            TEXT         NULL,

    CONSTRAINT fk_request_events_instance
        FOREIGN KEY (workflow_instance_id) REFERENCES workflow_instances (id) ON DELETE CASCADE,
    CONSTRAINT fk_request_events_actor
        FOREIGN KEY (actor_user_id) REFERENCES users (id) ON DELETE SET NULL
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci;

CREATE INDEX idx_request_events_instance ON request_events (workflow_instance_id, id);
CREATE INDEX idx_request_events_email ON request_events (email_pending);
CREATE INDEX idx_request_events_push ON request_events (push_status, next_push_at);

-- Emails someone has turned off; no row means they get it.
CREATE TABLE notification_opt_outs (
    user_id  BINARY(16)  NOT NULL,
    kind     VARCHAR(32) NOT NULL,
    PRIMARY KEY (user_id, kind),
    CONSTRAINT fk_notification_opt_outs_user
        FOREIGN KEY (user_id) REFERENCES users (id) ON DELETE CASCADE
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci;
