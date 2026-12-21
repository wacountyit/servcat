-- When a refresh token was exchanged for a new one. Kept apart from
-- `revoked_at` (signed out, password reset, deactivated) because an exchanged
-- token goes on working for a moment (see server::auth), a revoked one doesn't.
ALTER TABLE sessions
    ADD COLUMN rotated_at TIMESTAMP NULL AFTER expires_at;
