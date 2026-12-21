-- Requiring single sign-on, except for designated emergency accounts.
ALTER TABLE org_settings
    ADD COLUMN sso_only BOOLEAN NOT NULL DEFAULT FALSE AFTER allow_local_signup;

-- `has_setup_password`: still has the password the server was installed with.
ALTER TABLE users
    ADD COLUMN break_glass BOOLEAN NOT NULL DEFAULT FALSE AFTER is_active,
    ADD COLUMN has_setup_password BOOLEAN NOT NULL DEFAULT FALSE AFTER break_glass;

-- The account an existing install was set up with, unless its password has
-- been reset since.
UPDATE users SET has_setup_password = TRUE
    WHERE display_name = 'Bootstrap Administrator'
      AND password_hash IS NOT NULL
      AND NOT EXISTS (SELECT 1 FROM password_resets r
                      WHERE r.user_id = users.id AND r.used_at IS NOT NULL);
