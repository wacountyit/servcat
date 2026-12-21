UPDATE sessions SET revoked_at = rotated_at
    WHERE revoked_at IS NULL AND rotated_at IS NOT NULL;
ALTER TABLE sessions DROP COLUMN rotated_at;
