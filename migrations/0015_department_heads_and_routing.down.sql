ALTER TABLE org_settings DROP FOREIGN KEY fk_org_settings_fallback_group;
ALTER TABLE org_settings DROP CONSTRAINT chk_org_settings_head_self_escalation;
ALTER TABLE org_settings DROP CONSTRAINT chk_org_settings_reminder_days;
ALTER TABLE org_settings
    DROP COLUMN fallback_approver_group_id,
    DROP COLUMN support_contact,
    DROP COLUMN head_self_escalation,
    DROP COLUMN approval_reminder_days,
    DROP COLUMN escalate_to_delegate;
DROP TABLE approver_group_members;
DROP TABLE approver_groups;
ALTER TABLE departments DROP FOREIGN KEY fk_departments_head;
ALTER TABLE departments DROP FOREIGN KEY fk_departments_delegate;
ALTER TABLE departments
    DROP COLUMN head_user_id,
    DROP COLUMN delegate_user_id,
    DROP COLUMN delegation_active;
