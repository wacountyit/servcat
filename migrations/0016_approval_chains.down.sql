ALTER TABLE workflow_instances DROP FOREIGN KEY fk_instances_parent;
ALTER TABLE workflow_instances DROP COLUMN parent_instance_id;

ALTER TABLE pending_approvals DROP FOREIGN KEY fk_pending_approvals_chain_step;
ALTER TABLE pending_approvals DROP FOREIGN KEY fk_pending_approvals_decided_by;
-- Chain approvals have no meaning without their chain; superseded rows
-- become 'expired', the nearest status the old constraint allows.
DELETE FROM pending_approvals WHERE chain_step_id IS NOT NULL;
UPDATE pending_approvals SET status = 'expired' WHERE status = 'superseded';
ALTER TABLE pending_approvals
    DROP COLUMN chain_step_id,
    DROP COLUMN decided_by_user_id,
    MODIFY COLUMN status VARCHAR(16) NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'approved', 'rejected', 'expired'));

DROP TABLE instance_approval_steps;
DROP TABLE service_approval_steps;
