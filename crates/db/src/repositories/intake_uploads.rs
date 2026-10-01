use servcat_model::IntakeUpload;
use uuid::Uuid;

use crate::{DbError, Pool};

const SELECT: &str = "SELECT id, workflow_instance_id, field_key, original_filename, content_type, \
     size_bytes, storage_path, uploaded_by, created_at FROM intake_uploads";

pub struct NewIntakeUpload<'a> {
    pub id: Uuid,
    pub workflow_instance_id: Uuid,
    pub field_key: &'a str,
    pub original_filename: &'a str,
    pub content_type: &'a str,
    pub size_bytes: i64,
    pub storage_path: &'a str,
    pub uploaded_by: Uuid,
}

pub async fn create(pool: &Pool, new: &NewIntakeUpload<'_>) -> Result<IntakeUpload, DbError> {
    sqlx::query(
        "INSERT INTO intake_uploads \
         (id, workflow_instance_id, field_key, original_filename, content_type, size_bytes, \
          storage_path, uploaded_by) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(new.id)
    .bind(new.workflow_instance_id)
    .bind(new.field_key)
    .bind(new.original_filename)
    .bind(new.content_type)
    .bind(new.size_bytes)
    .bind(new.storage_path)
    .bind(new.uploaded_by)
    .execute(pool)
    .await?;

    get_by_id(pool, new.id)
        .await?
        .ok_or_else(|| DbError::NotFound {
            entity: "intake_upload",
            id: new.id.to_string(),
        })
}

pub async fn get_by_id(pool: &Pool, id: Uuid) -> Result<Option<IntakeUpload>, DbError> {
    let upload = sqlx::query_as::<_, IntakeUpload>(&format!("{SELECT} WHERE id = ?"))
        .bind(id)
        .fetch_optional(pool)
        .await?;
    Ok(upload)
}
