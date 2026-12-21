ALTER TABLE users
    DROP COLUMN has_setup_password,
    DROP COLUMN break_glass;
ALTER TABLE org_settings DROP COLUMN sso_only;
