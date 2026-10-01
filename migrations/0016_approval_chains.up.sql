-- Per-service approval chains: an ordered list of approval steps that must
-- all pass before a request's ticket is dispatched. Replaces approval steps
-- baked into a workflow graph for seeded services; hand-built graphs with
-- WaitForApproval steps keep working as before.
CREATE TABLE service_approval_steps (
    id           BINARY(16)   NOT NULL PRIMARY KEY,
    service_id   BINARY(16)   NOT NULL,
    position     INT          NOT NULL,
    step_type    VARCHAR(32)  NOT NULL
                     CHECK (step_type IN ('manager', 'department_head', 'finance', 'security', 'data_owner', 'group')),
    -- Required for step_type = 'group'; the approver_groups.name to route to.
    group_name   VARCHAR(100) NULL,
    created_at   TIMESTAMP    NOT NULL DEFAULT CURRENT_TIMESTAMP,

    CONSTRAINT fk_service_approval_steps_service
        FOREIGN KEY (service_id) REFERENCES service_catalog_items (id) ON DELETE CASCADE
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci;

CREATE INDEX idx_service_approval_steps_service ON service_approval_steps (service_id, position);

-- A request's own copy of its service's chain, taken when the chain
-- starts, so editing a service's steps never changes an in-flight request.
CREATE TABLE instance_approval_steps (
    id                    BINARY(16)   NOT NULL PRIMARY KEY,
    workflow_instance_id  BINARY(16)   NOT NULL,
    position              INT          NOT NULL,
    step_type             VARCHAR(32)  NOT NULL,
    group_name            VARCHAR(100) NULL,
    label                 VARCHAR(150) NOT NULL,
    status                VARCHAR(16)  NOT NULL DEFAULT 'waiting'
                              CHECK (status IN ('waiting', 'pending', 'approved', 'rejected', 'skipped')),
    -- How the approver(s) were chosen: direct, fallback, parent_department,
    -- delegate (escalated), or same_approver / parent_request for a skip.
    routed_via            VARCHAR(32)  NULL,
    routing_note          VARCHAR(500) NULL,
    -- For a department_head step: the department whose head (or active
    -- delegate) may decide it.
    department_id         BINARY(16)   NULL,
    -- Approvers resolved when the chain started (every step is resolved up
    -- front so a routing problem fails the submission, not a later
    -- approver's click). Re-resolved on activation to pick up changes;
    -- used as-is if that fails.
    planned_approver_ids  JSON         NULL,
    decided_by            BINARY(16)   NULL,
    decided_at            TIMESTAMP    NULL,
    comment               TEXT         NULL,
    activated_at          TIMESTAMP    NULL,
    reminded_at           TIMESTAMP    NULL,
    escalated_at          TIMESTAMP    NULL,
    created_at            TIMESTAMP    NOT NULL DEFAULT CURRENT_TIMESTAMP,

    CONSTRAINT fk_instance_steps_instance
        FOREIGN KEY (workflow_instance_id) REFERENCES workflow_instances (id) ON DELETE CASCADE,
    CONSTRAINT fk_instance_steps_department
        FOREIGN KEY (department_id) REFERENCES departments (id) ON DELETE SET NULL,
    CONSTRAINT fk_instance_steps_decided_by
        FOREIGN KEY (decided_by) REFERENCES users (id) ON DELETE SET NULL
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci;

CREATE INDEX idx_instance_steps_instance ON instance_approval_steps (workflow_instance_id, position);
CREATE INDEX idx_instance_steps_status ON instance_approval_steps (status, activated_at);

-- An approval step with several eligible approvers (a group, the fallback
-- group) gets one pending_approvals row per approver; once one decides, the
-- rest become 'superseded'. (`status`'s CHECK is column-level, so it's
-- replaced by redefining the column rather than dropped by name.)
ALTER TABLE pending_approvals
    MODIFY COLUMN status VARCHAR(16) NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'approved', 'rejected', 'expired', 'superseded')),
    ADD COLUMN chain_step_id       BINARY(16) NULL AFTER step_id,
    -- Who actually decided: the approver, or the head's active delegate.
    ADD COLUMN decided_by_user_id  BINARY(16) NULL AFTER comment,
    ADD CONSTRAINT fk_pending_approvals_chain_step
        FOREIGN KEY (chain_step_id) REFERENCES instance_approval_steps (id) ON DELETE CASCADE,
    ADD CONSTRAINT fk_pending_approvals_decided_by
        FOREIGN KEY (decided_by_user_id) REFERENCES users (id) ON DELETE SET NULL;

-- A request spawned by another (e.g. a laptop requested on a New Employee
-- form), which runs its own service's approval chain.
ALTER TABLE workflow_instances
    ADD COLUMN parent_instance_id BINARY(16) NULL AFTER catalog_item_id,
    ADD CONSTRAINT fk_instances_parent
        FOREIGN KEY (parent_instance_id) REFERENCES workflow_instances (id) ON DELETE SET NULL;
