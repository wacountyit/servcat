use axum::{
    Json,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::json;

/// Every handler returns this. Variants map to the HTTP status a client
/// should act on; the `Display` message is what actually reaches the
/// client, so internal error detail (SQL errors, connector response bodies,
/// stack-shaped context) is logged via `tracing` and never included here --
/// avoids leaking schema/infrastructure details to callers.
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("{0}")]
    BadRequest(String),

    #[error("authentication required")]
    Unauthorized,

    #[error("you do not have permission to do that")]
    Forbidden,

    #[error("{0}")]
    NotFound(String),

    #[error("{0}")]
    Conflict(String),

    /// 422: well-formed, but the content was rejected -- a failed field
    /// validation (with per-field messages) or a missing/stale self-help
    /// attestation.
    #[error("{message}")]
    Unprocessable {
        message: String,
        field_errors: Vec<servcat_workflow_engine::FieldError>,
    },

    /// 403 with a specific explanation (e.g. approving your own request).
    #[error("{0}")]
    ForbiddenReason(String),

    /// 409: the request can't be routed for approval. The requester sees
    /// `message` (friendly, with who to contact); `detail` (the specific
    /// setup problem) is only included in the response for staff -- see
    /// `ApiError::for_viewer` -- and is always logged.
    #[error("{message}")]
    Routing {
        message: String,
        code: &'static str,
        detail: String,
        show_detail: bool,
    },

    /// 429, with `Retry-After`.
    #[error("too many failed sign-ins; try again later")]
    TooManyAttempts { retry_after_seconds: u64 },

    #[error("internal error")]
    Internal,
}

impl ApiError {
    fn status(&self) -> StatusCode {
        match self {
            ApiError::BadRequest(_) => StatusCode::BAD_REQUEST,
            ApiError::Unauthorized => StatusCode::UNAUTHORIZED,
            ApiError::Forbidden => StatusCode::FORBIDDEN,
            ApiError::NotFound(_) => StatusCode::NOT_FOUND,
            ApiError::Conflict(_) => StatusCode::CONFLICT,
            ApiError::Unprocessable { .. } => StatusCode::UNPROCESSABLE_ENTITY,
            ApiError::ForbiddenReason(_) => StatusCode::FORBIDDEN,
            ApiError::Routing { .. } => StatusCode::CONFLICT,
            ApiError::TooManyAttempts { .. } => StatusCode::TOO_MANY_REQUESTS,
            ApiError::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    pub fn status_code(&self) -> StatusCode {
        self.status()
    }

    /// Builds the routing error for `problem`, naming `contact` as who the
    /// requester should get in touch with.
    pub fn routing(problem: &servcat_approvals::RoutingProblem, contact: Option<&str>) -> Self {
        let contact = contact
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .unwrap_or("an administrator");
        ApiError::Routing {
            message: format!(
                "This request can't be sent for approval yet because your approval routing \
                 (manager, department, or department head) isn't fully set up. Please contact \
                 {contact}."
            ),
            code: problem.code(),
            detail: problem.to_string(),
            show_detail: false,
        }
    }

    /// Reveals a routing error's specific reason when the person seeing it
    /// is staff (admin/agent), who can actually fix it.
    pub fn for_viewer(self, viewer: &servcat_model::User) -> Self {
        match self {
            ApiError::Routing {
                message,
                code,
                detail,
                ..
            } => ApiError::Routing {
                message,
                code,
                detail,
                show_detail: viewer.is_staff(),
            },
            other => other,
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.status();
        if status == StatusCode::INTERNAL_SERVER_ERROR {
            tracing::error!(error = %self, "internal error");
        }
        if let ApiError::Routing {
            message,
            code,
            detail,
            show_detail,
        } = &self
        {
            let mut body = json!({ "error": message, "reason": code });
            if *show_detail {
                body["detail"] = json!(detail);
            }
            return (status, Json(body)).into_response();
        }
        if let ApiError::TooManyAttempts {
            retry_after_seconds,
        } = &self
        {
            return (
                status,
                [(header::RETRY_AFTER, retry_after_seconds.to_string())],
                Json(json!({ "error": self.to_string() })),
            )
                .into_response();
        }
        if let ApiError::Unprocessable { field_errors, .. } = &self
            && !field_errors.is_empty()
        {
            let by_field: serde_json::Map<String, serde_json::Value> = field_errors
                .iter()
                .map(|e| (e.field_key.clone(), json!(e.message)))
                .collect();
            return (
                status,
                Json(json!({ "error": self.to_string(), "field_errors": by_field })),
            )
                .into_response();
        }
        (status, Json(json!({ "error": self.to_string() }))).into_response()
    }
}

impl From<servcat_db::DbError> for ApiError {
    fn from(err: servcat_db::DbError) -> Self {
        tracing::error!(error = %err, "database error");
        match err {
            servcat_db::DbError::NotFound { entity, id } => {
                ApiError::NotFound(format!("{entity} {id} not found"))
            }
            _ => ApiError::Internal,
        }
    }
}

impl From<servcat_approvals::ApprovalsError> for ApiError {
    fn from(err: servcat_approvals::ApprovalsError) -> Self {
        use servcat_approvals::ApprovalsError as E;
        match err {
            E::Db(inner) => inner.into(),
            E::NotFound(id) => ApiError::NotFound(format!("approval {id} not found")),
            E::AlreadyDecided(_) => {
                ApiError::Conflict("this approval was already decided or has expired".into())
            }
            E::NotTheApprover { .. } => ApiError::Forbidden,
            E::SelfApproval => {
                ApiError::ForbiddenReason("nobody can approve their own request".into())
            }
            E::RejectionNeedsReason => ApiError::Unprocessable {
                message: "please give a reason for rejecting this request".into(),
                field_errors: vec![servcat_workflow_engine::FieldError {
                    field_key: "comment".into(),
                    message: "A reason is required when rejecting.".into(),
                }],
            },
            // The orchestrator normally converts these itself (it knows
            // the org's support contact); this is the plain fallback.
            E::Routing(problem) => {
                tracing::error!(reason = problem.code(), detail = %problem, "approval routing misconfigured");
                ApiError::routing(&problem, None)
            }
        }
    }
}

impl From<servcat_workflow_engine::EngineError> for ApiError {
    fn from(err: servcat_workflow_engine::EngineError) -> Self {
        use servcat_workflow_engine::EngineError as E;
        match err {
            E::UnexpectedField { .. } => ApiError::BadRequest(err.to_string()),
            E::InvalidAnswers(field_errors) => ApiError::Unprocessable {
                message: "some answers need fixing before this request can continue".into(),
                field_errors,
            },
            E::WrongStepKind { .. } => ApiError::Conflict(
                "this request is not currently waiting on that kind of input".into(),
            ),
            E::UnknownStep(_) | E::EmptyGraph | E::TooManySteps(_) => {
                tracing::error!(error = %err, "workflow graph error");
                ApiError::Internal
            }
        }
    }
}
