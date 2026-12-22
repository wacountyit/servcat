DROP INDEX idx_instances_completed_at ON workflow_instances;
ALTER TABLE workflow_instances DROP COLUMN hold_reason, DROP COLUMN purged_at;
DROP TABLE retention_rules;
