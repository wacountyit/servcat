//! Files a requester attaches to a `File` field (e.g. a new hire's ID
//! photo). Unlike org/department seals (`crate::uploads`), these are
//! personal data: they live under `UPLOADS_DIR/intake/`, which the public
//! `/uploads` route refuses to serve, and are only ever read back through
//! `load_for_viewer`'s owner-or-staff check.

use std::path::Path;

use servcat_db::{
    Pool,
    repositories::{
        instances,
        intake_uploads::{self, NewIntakeUpload},
        workflow_definitions,
    },
};
use servcat_model::{
    FileAnswer, InputType, InstanceStatus, IntakeUpload, MAX_INTAKE_UPLOAD_BYTES, User,
};
use servcat_workflow_engine::{FieldError, validate::check_file};
use uuid::Uuid;

use crate::{error::ApiError, orchestrator::current_fields};

pub const INTAKE_SUBDIR: &str = "intake";

/// Request-body ceiling for a route that accepts an upload: the largest
/// file allowed plus room for a multipart form's other fields.
pub const MAX_UPLOAD_REQUEST_BYTES: usize = MAX_INTAKE_UPLOAD_BYTES as usize + 256 * 1024;

/// Identifies a file by its leading bytes rather than trusting the
/// client's `Content-Type` or file extension.
pub fn sniff_content_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(b"%PDF-") {
        Some("application/pdf")
    } else {
        None
    }
}

fn extension_for(content_type: &str) -> &'static str {
    match content_type {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "application/pdf" => "pdf",
        _ => "bin",
    }
}

/// Keeps only the last path segment of a client-supplied name, without
/// control characters, so it's safe to show and to put in a
/// `Content-Disposition` header.
pub fn sanitize_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && *c != '"')
        .take(200)
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        "upload".to_string()
    } else {
        cleaned.to_string()
    }
}

fn field_error(field_key: &str, message: impl Into<String>) -> ApiError {
    ApiError::Unprocessable {
        message: "the attached file was not accepted".into(),
        field_errors: vec![FieldError {
            field_key: field_key.to_string(),
            message: message.into(),
        }],
    }
}

/// Validates and stores an upload for `field_key` on the instance's
/// *current* step (so a requester can't attach files to a field they
/// aren't being asked), returning the answer value to submit for it.
pub async fn save(
    pool: &Pool,
    uploads_dir: &Path,
    instance_id: Uuid,
    requester: &User,
    field_key: &str,
    filename: &str,
    bytes: &[u8],
) -> Result<FileAnswer, ApiError> {
    let instance = instances::get_by_id(pool, instance_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("request not found".into()))?;
    if instance.requester_user_id != requester.id {
        return Err(ApiError::Forbidden);
    }
    if instance.status != InstanceStatus::InProgress {
        return Err(ApiError::Conflict(
            "this request is not currently awaiting input".into(),
        ));
    }
    let definition = workflow_definitions::get_by_id(pool, instance.workflow_definition_id)
        .await?
        .ok_or(ApiError::Internal)?;
    let field = current_fields(&definition, &instance.current_step_id)
        .into_iter()
        .find(|f| f.field_key == field_key && f.input_type == InputType::File)
        .ok_or_else(|| {
            ApiError::BadRequest(format!(
                "'{field_key}' is not a file field on this request's current step"
            ))
        })?;

    if bytes.len() as u64 > MAX_INTAKE_UPLOAD_BYTES {
        return Err(field_error(field_key, "is too large"));
    }
    let content_type = sniff_content_type(bytes)
        .ok_or_else(|| field_error(field_key, "isn't a recognized image or PDF file"))?;

    let id = Uuid::new_v4();
    let answer = FileAnswer {
        upload_id: id,
        filename: sanitize_filename(filename),
        content_type: content_type.to_string(),
        size_bytes: bytes.len() as u64,
    };
    check_file(&answer, field.file.as_ref()).map_err(|message| field_error(field_key, message))?;

    let relative = format!(
        "{INTAKE_SUBDIR}/{instance_id}/{id}.{}",
        extension_for(content_type)
    );
    let path = uploads_dir.join(&relative);
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(|e| {
            tracing::error!(error = %e, "failed to create intake uploads directory");
            ApiError::Internal
        })?;
    }
    tokio::fs::write(&path, bytes).await.map_err(|e| {
        tracing::error!(error = %e, "failed to write intake upload");
        ApiError::Internal
    })?;

    intake_uploads::create(
        pool,
        &NewIntakeUpload {
            id,
            workflow_instance_id: instance_id,
            field_key,
            original_filename: &answer.filename,
            content_type,
            size_bytes: bytes.len() as i64,
            storage_path: &relative,
            uploaded_by: requester.id,
        },
    )
    .await?;

    Ok(answer)
}

/// The upload and its bytes, if `viewer` may see the instance it belongs
/// to: its requester, or an admin/agent (the same rule as the request
/// detail page and `GET /api/instances/{id}`).
pub async fn load_for_viewer(
    pool: &Pool,
    uploads_dir: &Path,
    instance_id: Uuid,
    upload_id: Uuid,
    viewer: &User,
) -> Result<(IntakeUpload, Vec<u8>), ApiError> {
    let not_found = || ApiError::NotFound("file not found".into());
    let instance = instances::get_by_id(pool, instance_id)
        .await?
        .ok_or_else(not_found)?;
    let is_owner = instance.requester_user_id == viewer.id;
    let is_staff = viewer.is_staff();
    if !is_owner
        && !is_staff
        && !servcat_db::repositories::approvals::is_involved_approver(pool, instance_id, viewer.id)
            .await?
    {
        return Err(ApiError::Forbidden);
    }
    let upload = intake_uploads::get_by_id(pool, upload_id)
        .await?
        .filter(|u| u.workflow_instance_id == instance_id)
        .ok_or_else(not_found)?;
    if upload
        .storage_path
        .split('/')
        .any(|s| s == ".." || s.is_empty())
    {
        return Err(not_found());
    }
    let bytes = tokio::fs::read(uploads_dir.join(&upload.storage_path))
        .await
        .map_err(|_| not_found())?;
    Ok((upload, bytes))
}

/// Response headers for serving an intake upload back: never sniffed or
/// cached by shared caches, and shown inline under its original name.
pub fn response_headers(upload: &IntakeUpload) -> [(axum::http::HeaderName, String); 4] {
    use axum::http::header;
    [
        (header::CONTENT_TYPE, upload.content_type.clone()),
        (
            header::CONTENT_DISPOSITION,
            format!(
                "inline; filename=\"{}\"",
                sanitize_filename(&upload.original_filename)
            ),
        ),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
        (header::CACHE_CONTROL, "private, no-store".to_string()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_by_magic_bytes_not_extension() {
        assert_eq!(
            sniff_content_type(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0]),
            Some("image/png")
        );
        assert_eq!(
            sniff_content_type(&[0xFF, 0xD8, 0xFF, 0xE0]),
            Some("image/jpeg")
        );
        assert_eq!(
            sniff_content_type(b"RIFF\0\0\0\0WEBPVP8 "),
            Some("image/webp")
        );
        assert_eq!(sniff_content_type(b"<svg onload=alert(1)>"), None);
        assert_eq!(sniff_content_type(b""), None);
    }

    #[test]
    fn filenames_lose_paths_quotes_and_control_characters() {
        assert_eq!(sanitize_filename("C:\\Users\\me\\photo.jpg"), "photo.jpg");
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename("a\"b\r\n.png"), "ab.png");
        assert_eq!(sanitize_filename("   "), "upload");
    }
}
