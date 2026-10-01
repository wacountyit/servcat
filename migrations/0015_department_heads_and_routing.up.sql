-- Department heads (and an optional delegate who covers while the head is
-- out), named approver groups (finance, security, a fallback group, ...),
-- and the org-wide settings that decide where a request goes when its
-- normal approver can't be resolved.
ALTER TABLE departments
    ADD COLUMN head_user_id        BINARY(16) NULL AFTER parent_department_id,
    ADD COLUMN delegate_user_id    BINARY(16) NULL AFTER head_user_id,
    -- While true, the delegate sees and can decide the head's department-
    -- head approvals. The head's own approvals are never routed to them
    -- otherwise (except by the reminder escalation, see org_settings).
    ADD COLUMN delegation_active   BOOLEAN    NOT NULL DEFAULT FALSE AFTER delegate_user_id,
    ADD CONSTRAINT fk_departments_head
        FOREIGN KEY (head_user_id) REFERENCES users (id) ON DELETE SET NULL,
    ADD CONSTRAINT fk_departments_delegate
        FOREIGN KEY (delegate_user_id) REFERENCES users (id) ON DELETE SET NULL;

CREATE TABLE approver_groups (
    id           BINARY(16)   NOT NULL PRIMARY KEY,
    name         VARCHAR(100) NOT NULL,
    description  VARCHAR(500) NULL,
    created_at   TIMESTAMP    NOT NULL DEFAULT CURRENT_TIMESTAMP,

    CONSTRAINT uq_approver_groups_name UNIQUE (name)
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci;

CREATE TABLE approver_group_members (
    group_id    BINARY(16) NOT NULL,
    user_id     BINARY(16) NOT NULL,
    added_at    TIMESTAMP  NOT NULL DEFAULT CURRENT_TIMESTAMP,

    PRIMARY KEY (group_id, user_id),
    CONSTRAINT fk_group_members_group
        FOREIGN KEY (group_id) REFERENCES approver_groups (id) ON DELETE CASCADE,
    CONSTRAINT fk_group_members_user
        FOREIGN KEY (user_id) REFERENCES users (id) ON DELETE CASCADE
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci;

ALTER TABLE org_settings
    -- Where a request goes when its approver can't be resolved (no manager,
    -- no department head, ...). NULL keeps the hard 409 instead.
    ADD COLUMN fallback_approver_group_id  BINARY(16)   NULL,
    -- Shown to a requester whose request can't be routed ("contact ...").
    ADD COLUMN support_contact             VARCHAR(255) NULL,
    -- When the requester is their own department's head.
    ADD COLUMN head_self_escalation        VARCHAR(32)  NOT NULL DEFAULT 'parent_department',
    ADD COLUMN approval_reminder_days      INT          NOT NULL DEFAULT 3,
    ADD COLUMN escalate_to_delegate        BOOLEAN      NOT NULL DEFAULT TRUE,
    ADD CONSTRAINT chk_org_settings_head_self_escalation
        CHECK (head_self_escalation IN ('parent_department', 'fallback_group')),
    ADD CONSTRAINT chk_org_settings_reminder_days CHECK (approval_reminder_days >= 1),
    ADD CONSTRAINT fk_org_settings_fallback_group
        FOREIGN KEY (fallback_approver_group_id) REFERENCES approver_groups (id)
        ON DELETE SET NULL;
