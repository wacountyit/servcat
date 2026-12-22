DROP TABLE directory_sync_runs;
DROP TABLE directory_department_mappings;
DROP TABLE directory_role_mappings;
ALTER TABLE org_settings DROP COLUMN directory_sync;
ALTER TABLE user_roles DROP COLUMN from_directory;
ALTER TABLE users
    DROP COLUMN directory_deactivated,
    DROP COLUMN job_title;
