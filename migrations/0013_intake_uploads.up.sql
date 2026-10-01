-- Files a requester attaches to a request's `file` field (e.g. a new
-- hire's ID photo). Stored under UPLOADS_DIR/intake/, which the public
-- /uploads route refuses to serve -- these are personal data, served only
-- through an authenticated route to the requester and staff. An answer
-- references a row here by id; the server, not the client, fills in the
-- filename/type/size the workflow engine validates.
CREATE TABLE intake_uploads (
    id                     BINARY(16)   NOT NULL PRIMARY KEY,
    workflow_instance_id   BINARY(16)   NOT NULL,
    field_key              VARCHAR(100) NOT NULL,
    original_filename      VARCHAR(255) NOT NULL,
    content_type           VARCHAR(100) NOT NULL,
    size_bytes             BIGINT       NOT NULL,
    storage_path           VARCHAR(512) NOT NULL,
    uploaded_by            BINARY(16)   NULL,
    created_at             TIMESTAMP    NOT NULL DEFAULT CURRENT_TIMESTAMP,

    CONSTRAINT fk_intake_uploads_instance
        FOREIGN KEY (workflow_instance_id) REFERENCES workflow_instances (id)
        ON DELETE CASCADE,
    CONSTRAINT fk_intake_uploads_uploaded_by
        FOREIGN KEY (uploaded_by) REFERENCES users (id)
        ON DELETE SET NULL
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci;

CREATE INDEX idx_intake_uploads_instance ON intake_uploads (workflow_instance_id);
