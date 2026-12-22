use std::time::Duration;

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{error::ApiError, metrics, state::AppState};

/// A load balancer asking doesn't wait longer than this.
const PATIENCE: Duration = Duration::from_secs(3);

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/health", get(health))
        .route("/health/ready", get(ready))
        .route("/metrics", get(show_metrics))
}

/// The process is up. Says nothing about the database, since restarting
/// ServCat wouldn't fix that.
async fn health() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

/// Whether to send people here: the database answers, and has the schema
/// this version needs.
async fn ready(State(state): State<AppState>) -> Response {
    let check = servcat_db::migrations_applied(&state.pool);
    let (database, migrations) = match tokio::time::timeout(PATIENCE, check).await {
        Ok(Ok(true)) => ("ok", "ok"),
        Ok(Ok(false)) => ("ok", "pending"),
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "not ready: the database check failed");
            ("unavailable", "unknown")
        }
        Err(_) => {
            tracing::warn!("not ready: the database took too long to answer");
            ("unavailable", "unknown")
        }
    };
    let (code, status) = if migrations == "ok" {
        (StatusCode::OK, "ok")
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "unavailable")
    };
    let body = json!({ "status": status, "database": database, "migrations": migrations });
    (code, Json(body)).into_response()
}

async fn show_metrics(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let Some(token) = &state.config.metrics_token else {
        return Err(ApiError::NotFound("metrics are off".into()));
    };
    let given = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    // Comparing hashes doesn't let timing give the token away.
    if Sha256::digest(given) != Sha256::digest(token) {
        return Err(ApiError::Unauthorized);
    }
    let kind = [(header::CONTENT_TYPE, "text/plain; version=0.0.4")];
    Ok((kind, metrics::render(&state).await?).into_response())
}
