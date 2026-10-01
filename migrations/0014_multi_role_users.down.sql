-- Lossy for a user holding several roles: users.role can only hold one, so
-- each user gets the most privileged role they held (admin > agent >
-- approver, with department_head folded into approver).
ALTER TABLE users
    ADD COLUMN role VARCHAR(16) NOT NULL DEFAULT 'requester'
        CHECK (role IN ('requester', 'approver', 'agent', 'admin')) AFTER manager_user_id;

UPDATE users u SET u.role = CASE
    WHEN EXISTS (SELECT 1 FROM user_roles r WHERE r.user_id = u.id AND r.role_id = 'admin') THEN 'admin'
    WHEN EXISTS (SELECT 1 FROM user_roles r WHERE r.user_id = u.id AND r.role_id = 'agent') THEN 'agent'
    WHEN EXISTS (SELECT 1 FROM user_roles r WHERE r.user_id = u.id
                 AND r.role_id IN ('approver', 'department_head')) THEN 'approver'
    ELSE 'requester'
END;

CREATE INDEX idx_users_role ON users (role);
DROP TABLE user_roles;
DROP TABLE roles;
